#![no_std]
#![no_main]
// The probe-rustz diagnostic image omits the command utilities (and their
// embedded payloads) to keep its init carrier within the kernel's 512-page
// image/mapping limits while embedding the rustz compiler.
#![cfg_attr(rustix_rustz_probe, allow(dead_code))]

extern crate alloc;

#[cfg(not(rustix_child_probe))]
use alloc::boxed::Box;
#[cfg(not(rustix_child_probe))]
use alloc::vec::Vec;
use core::arch::asm;
#[cfg(not(test))]
use core::panic::PanicInfo;

#[global_allocator]
static ALLOCATOR: rustix_user::UserAllocator = rustix_user::UserAllocator::new();

const FAULT_MESSAGE: &[u8] = b"rustix-init: invalid user buffer returned EFAULT\n";
const WAIT_MESSAGE: &[u8] =
    b"rustix-init: blocking wait copied child status 7 after EFAULT retry\n";
const USER_STACK_BASE: u64 = 0x0000_7fff_ffff_f000;
const USER_STACK_GUARD_ADDRESS: u64 = USER_STACK_BASE - 0x1000;
const HEAP_MESSAGE: &[u8] = b"rustix-init: heap Vec and Box round-trip ok\n";
const MULTI_PAGE_MESSAGE: &[u8] = b"rustix-init: multi-page mmap zero/write/unmap ok\n";
const SPAWN_MESSAGE: &[u8] = b"rustix-init: spawn copied user ELF and enforced task capacity\n";
#[cfg(any(
    rustix_spawner_probe,
    all(
        not(rustix_child_probe),
        not(rustix_fault_probe),
        not(rustix_exec_probe),
        not(rustix_exec_target_probe)
    )
))]
const CHILD_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-child.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const SPAWNER_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-spawner.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const EXEC_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-exec.elf"));
#[cfg(rustix_exec_probe)]
const EXEC_TARGET_IMAGE: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/rustix-exec-target.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const SDK_HELLO_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-hello.elf"));
#[cfg(rustix_rustz_probe)]
const RUSTZ_HELLO_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustz-hello.elf"));
#[cfg(rustix_rustz_probe)]
const RUSTZ_BOUNDS_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustz-bounds.elf"));
#[cfg(rustix_rustz_probe)]
const RUSTZ_COMPILER_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustz.elf"));
#[cfg(rustix_rustz_probe)]
const RUSTZ_INPUT_PATH: &[u8] = b"/rustz/input.rs\0";
#[cfg(rustix_rustz_probe)]
const RUSTZ_OUTPUT_PATH: &[u8] = b"/rustz/output\0";
#[cfg(rustix_rustz_probe)]
const RUSTZ_BAD_INPUT_PATH: &[u8] = b"/rustz/bad.rs\0";
#[cfg(rustix_rustz_probe)]
const RUSTZ_SOURCE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustz-on-rustix.rs"));
#[cfg(rustix_rustz_probe)]
const RUSTZ_HELPERS_SOURCE: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/rustz-on-rustix-helpers.rs"));
#[cfg(rustix_rustz_probe)]
const RUSTZ_HELPERS_PATH: &[u8] = b"/rustz/helpers.rs\0";
#[cfg(rustix_rustz_probe)]
const RUSTZ_BAD_SOURCE: &[u8] = b"fn main() {\n    let x = 1 + true;\n}\n";
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const HELLO_EXEC_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-hello-exec.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const LOGIN_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-login.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe),
    rustix_account_sudo_probe
))]
const USERCTL_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-userctl.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe),
    rustix_account_sudo_probe
))]
const HELLO_SUDO_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-hello-sudo.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const SHELL_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-shell.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const CAT_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-cat.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const LS_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-ls.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const MKDIR_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-mkdir.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const TOUCH_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-touch.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const CP_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-cp.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const MV_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-mv.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const RM_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-rm.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const RMDIR_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-rmdir.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const ECHO_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-echo.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const SHUTDOWN_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-shutdown.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const REBOOT_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-reboot.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const SUDO_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-sudo.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const EDITT_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-editt.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const HEAD_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-head.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const TAIL_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-tail.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const WC_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-wc.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const GREP_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-grep.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const FIND_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-find.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const DU_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-du.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const STAT_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-stat.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const CHMOD_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-chmod.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const CKSUM_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-cksum.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const SHA256SUM_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-sha256sum.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const BASE64_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-base64.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const ENV_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-env.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const PRINTENV_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-printenv.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const WHOAMI_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-whoami.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const ID_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-id.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const DATE_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-date.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const UNAME_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-uname.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const PS_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-ps.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const KILL_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-kill.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const TEST_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-test.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const SLEEP_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-sleep.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const TRUE_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-true.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const FALSE_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-false.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const PWD_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-pwd.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const DISKUTIL_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-diskutil.elf"));
#[cfg(all(
    not(rustix_child_probe),
    not(rustix_fault_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
const PIPE_PROBE_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustix-pipe-probe.elf"));
/// Path the filesystem-launch round writes the SDK sample to on RWFS.
const SDK_FS_PATH_BYTES: &[u8] = b"/usr/bin/rustix-hello\0";
const SDK_FS_WRITTEN_MESSAGE: &[u8] =
    b"rustix-init: SDK sample written to persistent storage via open/write\n";
const SDK_FS_SPAWNED_MESSAGE: &[u8] =
    b"rustix-init: SDK sample spawned by path with argv from persistent storage\n";
const SDK_FS_EXISTING_MESSAGE: &[u8] =
    b"rustix-init: SDK sample spawned by path from existing persistent file\n";
const SDK_FS_SEARCHED_MESSAGE: &[u8] = b"rustix-init: SDK sample launched by executable search\n";
const SDK_FS_EXEC_MESSAGE: &[u8] = b"rustix-init: SDK sample exec-by-path replacement verified\n";
const SDK_FS_CHDIR_MESSAGE: &[u8] = b"rustix-init: chdir/getcwd and relative open verified\n";
const SDK_FS_SKIPPED_MESSAGE: &[u8] =
    b"rustix-init: SDK filesystem launch skipped (no persistent volume)\n";

#[cfg(rustix_child_probe)]
#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    let stack_pointer: u64;
    // SAFETY: Reading the current stack register does not access memory.
    unsafe {
        asm!("mov {}, rsp", out(reg) stack_pointer, options(nomem, nostack, preserves_flags))
    };
    let Some(first_stack_byte) = stack_pointer.checked_sub(1) else {
        rustix_user::exit(71)
    };
    let Some(second_stack_page_byte) =
        stack_pointer.checked_sub(rustix_user::USER_ANONYMOUS_PAGE_BYTES as u64 + 1)
    else {
        rustix_user::exit(72)
    };
    // SAFETY: Each child is spawned with a two-page zero-filled stack, and both
    // addresses lie in its two mapped pages below the initial stack pointer.
    if unsafe {
        (first_stack_byte as *const u8).read_volatile() != 0
            || (second_stack_page_byte as *const u8).read_volatile() != 0
    } {
        rustix_user::exit(73);
    }
    if rustix_user::write_all(
        rustix_user::STDOUT,
        b"rustix-child: real child entered ring 3 with zeroed two-page stack and is exiting\n",
    )
    .is_err()
    {
        exit(70);
    }
    rustix_user::exit(7)
}

#[cfg(all(
    not(rustix_child_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    #[cfg(all(rustix_fault_probe, not(rustix_invalid_syscall_return_probe)))]
    trigger_user_fault();

    #[cfg(rustix_invalid_syscall_return_probe)]
    trigger_invalid_syscall_return();

    #[cfg(not(rustix_fault_probe))]
    rustix_user::run_main(init_main)
}

#[cfg(rustix_spawner_probe)]
#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    rustix_user::run_main(spawner_main)
}

#[cfg(rustix_exec_probe)]
#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    rustix_user::run_main(exec_main)
}

#[cfg(rustix_exec_target_probe)]
#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    rustix_user::run_main(exec_target_main)
}

/// Pipe probe: argv[1] selects the mode — a decimal fd writes the marker
/// there and exits 7; anything else spins reading terminal input until
/// signaled (Terminate signal delivery at its next read syscall entry).
#[cfg(rustix_pipe_probe)]
#[unsafe(no_mangle)]
#[unsafe(naked)]
pub unsafe extern "C" fn _start() -> ! {
    core::arch::naked_asm!("mov rdi, rsp", "call {start}", "ud2", start = sym rustix_pipe_probe_start)
}

#[cfg(rustix_pipe_probe)]
#[unsafe(no_mangle)]
pub extern "C" fn rustix_pipe_probe_start(entry_rsp: *const usize) -> ! {
    // SAFETY: entry_rsp is the untouched stack pointer from the naked stub;
    // the kernel's initial-stack layout guarantees argv pointers to
    // NUL-terminated strings in this process's own stack.
    let (argc, argv_ptr, _envp_ptr) = unsafe { rustix_user::initial_stack_args_at(entry_rsp) };
    if argc < 2 {
        exit(61);
    }
    let fd_pointer = unsafe { argv_ptr.add(1).read() };
    let fd_text =
        unsafe { core::ffi::CStr::from_ptr(fd_pointer.cast::<core::ffi::c_char>()) }.to_bytes();
    // Two modes by argv[1]: a decimal fd means "write the marker there and
    // exit 7"; anything else is the long-lived signal target that spins on
    // terminal reads. (Spinning is safe here only because the parent kills
    // this process — pending-signal delivery at its next syscall entry —
    // rather than trying to out-spin it.)
    if fd_text.first().is_some_and(|byte| byte.is_ascii_digit()) {
        let mut fd: u64 = 0;
        for byte in fd_text {
            if !byte.is_ascii_digit() {
                exit(61);
            }
            fd = fd * 10 + u64::from(byte - b'0');
        }
        if rustix_user::write_all(fd, b"pipe-ok").is_err() {
            exit(62);
        }
        exit(7);
    }
    // Long-lived signal target: spin on terminal reads; a pending signal
    // is delivered (and terminates this process) at the next read entry.
    loop {
        let mut byte = [0u8; 1];
        match rustix_user::read(0, &mut byte) {
            _ => core::hint::spin_loop(),
        }
    }
}

/// A child that itself spawns: verifies nested spawn, repeated slot reuse
/// beyond the concurrent capacity, and parent-exit orphan reparenting.
#[cfg(rustix_spawner_probe)]
fn spawner_main() -> i32 {
    let child_image = match rustix_user::mmap_region(CHILD_IMAGE.len()) {
        Ok(region) => region,
        Err(_) => exit(180),
    };
    // SAFETY: The kernel returned a writable region large enough for the
    // embedded ELF; both source and destination are valid user mappings.
    unsafe {
        core::ptr::copy_nonoverlapping(
            CHILD_IMAGE.as_ptr(),
            child_image.as_mut_ptr(),
            CHILD_IMAGE.len(),
        );
    }
    let child_user_bytes =
        unsafe { core::slice::from_raw_parts(child_image.as_mut_ptr(), CHILD_IMAGE.len()) };
    // Five sequential spawn/wait/reap rounds reuse the same bounded task,
    // root, and stack slots; only three processes may exist concurrently.
    for _ in 0..5 {
        let pid = match rustix_user::spawn(child_user_bytes, 2) {
            Ok(pid) => pid,
            Err(_) => exit(181),
        };
        let mut status = i32::MIN;
        match rustix_user::wait(pid, Some(&mut status)) {
            Ok(waited) if waited == pid && status == 7 => {}
            _ => exit(182),
        }
    }
    if rustix_user::write_all(
        rustix_user::STDOUT,
        b"rustix-spawner: nested spawn/wait reuse passed five rounds\n",
    )
    .is_err()
    {
        exit(183);
    }
    // Leave one child unwaited: this parent exits first, so the kernel
    // supervisor adopts it and reclaims it when it has exited before reusing
    // bounded process/task slots for a later spawn.
    if rustix_user::spawn(child_user_bytes, 2).is_err() {
        exit(184);
    }
    if rustix_user::munmap_region(child_image).is_err() {
        exit(185);
    }
    if rustix_user::write_all(
        rustix_user::STDOUT,
        b"rustix-spawner: leaving one orphan for kernel reap\n",
    )
    .is_err()
    {
        exit(186);
    }
    9
}

/// Exec tester: exercises failed exec (process must remain usable) and then
/// replaces itself with the target image, which exits with status 23.
#[cfg(rustix_exec_probe)]
fn exec_main() -> i32 {
    if rustix_user::write_all(
        rustix_user::STDOUT,
        b"rustix-exec: pre-exec image running\n",
    )
    .is_err()
    {
        exit(190);
    }
    let target_image = match rustix_user::mmap_region(EXEC_TARGET_IMAGE.len()) {
        Ok(region) => region,
        Err(_) => exit(191),
    };
    // SAFETY: The region is writable and large enough for the embedded ELF.
    unsafe {
        core::ptr::copy_nonoverlapping(
            EXEC_TARGET_IMAGE.as_ptr(),
            target_image.as_mut_ptr(),
            EXEC_TARGET_IMAGE.len(),
        );
    }
    // Failed exec with an invalid source pointer must return EFAULT and leave
    // this image running.
    let invalid_exec = rustix_user::syscall(rustix_user::SYS_EXEC, [0x5000_0000, 1, 1, 0, 0, 0]);
    if invalid_exec != -3 {
        exit(192);
    }
    // SAFETY: The mapping is writable; corrupting the ELF magic exercises a
    // clean load failure without touching the running image.
    unsafe { target_image.as_mut_ptr().write_volatile(0) };
    let malformed = {
        let bytes = unsafe {
            core::slice::from_raw_parts(target_image.as_mut_ptr(), EXEC_TARGET_IMAGE.len())
        };
        rustix_user::exec(bytes, 2)
    };
    if !matches!(malformed, Err(rustix_user::SyscallError::InvalidArgument)) {
        exit(193);
    }
    // SAFETY: Restore the valid image bytes in the same writable mapping.
    unsafe {
        core::ptr::copy_nonoverlapping(
            EXEC_TARGET_IMAGE.as_ptr(),
            target_image.as_mut_ptr(),
            EXEC_TARGET_IMAGE.len(),
        );
    }
    if rustix_user::write_all(
        rustix_user::STDOUT,
        b"rustix-exec: failed exec left original image usable\n",
    )
    .is_err()
    {
        exit(197);
    }
    let target_bytes =
        unsafe { core::slice::from_raw_parts(target_image.as_mut_ptr(), EXEC_TARGET_IMAGE.len()) };
    if let Err(error) = rustix_user::exec(target_bytes, 2) {
        let _ = rustix_user::write_fmt(
            rustix_user::STDOUT,
            format_args!("rustix-exec: replacement failed: {:?}\n", error),
        );
        exit(194);
    }
    // A successful exec never returns; reaching here is a contract violation.
    exit(195)
}

/// Replacement image entered through exec: verifies its fresh zeroed stack.
#[cfg(rustix_exec_target_probe)]
fn exec_target_main() -> i32 {
    let stack_pointer: u64;
    // SAFETY: Reading the current stack register does not access memory.
    unsafe {
        asm!("mov {}, rsp", out(reg) stack_pointer, options(nomem, nostack, preserves_flags))
    };
    let Some(first_stack_byte) = stack_pointer.checked_sub(1) else {
        exit(198);
    };
    let Some(second_stack_page_byte) =
        stack_pointer.checked_sub(rustix_user::USER_ANONYMOUS_PAGE_BYTES as u64 + 1)
    else {
        exit(199);
    };
    // SAFETY: Exec prepared a two-page zero-filled stack; both addresses lie
    // in its mapped pages below the initial stack pointer.
    if unsafe {
        (first_stack_byte as *const u8).read_volatile() != 0
            || (second_stack_page_byte as *const u8).read_volatile() != 0
    } {
        exit(200);
    }
    if rustix_user::write_all(
        rustix_user::STDOUT,
        b"rustix-exec: replacement image entered ring 3 with zeroed stack\n",
    )
    .is_err()
    {
        exit(196);
    }
    23
}

/// Byte length of `/var/log/sudo.log` before this boot's sudo round, so
/// the audit check verifies only lines appended by this round instead of
/// passing forever on earlier boots' lines already in the first bufferful.
/// A missing log counts as 0. `#[inline(never)]`: the discard buffer must
/// not grow `init_main`'s already-large stack frame.
#[cfg(all(
    not(rustix_fault_probe),
    not(rustix_child_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
#[inline(never)]
fn sudo_log_prefix_len() -> usize {
    let sudo_log_path = match core::ffi::CStr::from_bytes_with_nul(b"/var/log/sudo.log\0") {
        Ok(path) => path,
        Err(_) => exit(253),
    };
    match rustix_user::open(sudo_log_path, 0) {
        Ok(fd) => {
            let mut total = 0usize;
            let mut discard = [0u8; 512];
            loop {
                match rustix_user::read(fd, &mut discard) {
                    Ok(0) => break,
                    Ok(read) => total += read,
                    Err(_) => exit(254),
                }
            }
            let _ = rustix_user::close(fd);
            total
        }
        Err(rustix_user::SyscallError::NoSuchFileOrDirectory) => 0,
        Err(_) => exit(253),
    }
}

/// Verify this boot's sudo round appended its audit lines to
/// `/var/log/sudo.log`: skip the pre-round prefix (in bounded chunks) and
/// check only the suffix — `result=ok` always, `result=fail` only when
/// this boot attempted a wrong password. `#[inline(never)]` for the same
/// stack-frame reason as `sudo_log_prefix_len`.
#[cfg(all(
    not(rustix_fault_probe),
    not(rustix_child_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
#[inline(never)]
fn verify_sudo_audit_suffix(prefix_len: usize, wrong_password_attempted: bool) {
    let sudo_log_path = match core::ffi::CStr::from_bytes_with_nul(b"/var/log/sudo.log\0") {
        Ok(path) => path,
        Err(_) => exit(253),
    };
    let Ok(fd) = rustix_user::open(sudo_log_path, 0) else {
        exit(253);
    };
    let mut remaining_prefix = prefix_len;
    let mut discard = [0u8; 512];
    while remaining_prefix > 0 {
        let want = remaining_prefix.min(discard.len());
        match rustix_user::read(fd, &mut discard[..want]) {
            Ok(0) => break,
            Ok(read) => remaining_prefix -= read,
            Err(_) => exit(254),
        }
    }
    let mut buffer = [0u8; 2048];
    let mut len = 0usize;
    loop {
        if len == buffer.len() {
            break;
        }
        match rustix_user::read(fd, &mut buffer[len..]) {
            Ok(0) => break,
            Ok(read) => len += read,
            Err(_) => exit(254),
        }
    }
    let _ = rustix_user::close(fd);
    let text = &buffer[..len];
    let contains = |needle: &[u8]| text.windows(needle.len()).any(|window| window == needle);
    if !contains(b"cmd=/usr/bin/rustix-hello result=ok") {
        exit(254);
    }
    if wrong_password_attempted && !contains(b"cmd=/usr/bin/rustix-hello result=fail") {
        exit(254);
    }
    if rustix_user::write_all(
        rustix_user::STDOUT,
        b"rustix-init: sudo audit log verified\n",
    )
    .is_err()
    {
        exit(254);
    }
}

#[cfg(rustix_account_sudo_probe)]
fn account_sudo_test_password(bytes: &mut [u8; 16]) -> Option<&str> {
    let mut value =
        rustix_user::monotonic_nanos().ok()? ^ rustix_user::getpid().ok()?.rotate_left(29);
    for byte in bytes.iter_mut().rev() {
        let nibble = (value & 0x0f) as u8;
        *byte = if nibble < 10 {
            b'0' + nibble
        } else {
            b'a' + (nibble - 10)
        };
        value >>= 4;
    }
    core::str::from_utf8(bytes).ok()
}

#[cfg(all(
    not(rustix_fault_probe),
    not(rustix_child_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
fn init_main() -> i32 {
    {
        // SAFETY: The kernel maps this byte in the newly allocated initial stack
        // page and clears the page before entering this diagnostic process.
        if unsafe { (USER_STACK_BASE as *const u8).read_volatile() } != 0 {
            exit(130);
        }

        let version = rustix_user::abi_version().unwrap_or(0);
        if version != rustix_user::ABI_VERSION {
            exit(120);
        }

        if !matches!(
            rustix_user::mmap(0),
            Err(rustix_user::SyscallError::InvalidArgument)
        ) {
            exit(136);
        }
        if !matches!(
            rustix_user::mmap(rustix_user::USER_ANONYMOUS_PAGE_BYTES + 1),
            Err(rustix_user::SyscallError::TooBig)
        ) {
            exit(137);
        }
        let protected_stack_unmap = rustix_user::syscall(
            rustix_user::SYS_MUNMAP,
            [
                USER_STACK_BASE,
                rustix_user::USER_ANONYMOUS_PAGE_BYTES as u64,
                0,
                0,
                0,
                0,
            ],
        );
        if protected_stack_unmap != -1 {
            exit(138);
        }

        let anonymous_page = match rustix_user::mmap(1) {
            Ok(region) => region,
            Err(_) => exit(131),
        };
        let anonymous_pointer = anonymous_page.as_mut_ptr();
        // SAFETY: The kernel returns one mapped, zeroed, writable user page, and
        // this process has exclusive access to its new anonymous region.
        unsafe {
            if anonymous_pointer.read_volatile() != 0 {
                exit(132);
            }
            anonymous_pointer.write_volatile(0x5a);
            if anonymous_pointer.read_volatile() != 0x5a {
                exit(133);
            }
        }
        let anonymous_address = anonymous_page.address();
        if rustix_user::munmap(anonymous_page).is_err() {
            exit(134);
        }
        let unmapped_write = rustix_user::syscall(
            rustix_user::SYS_WRITE,
            [rustix_user::STDOUT, anonymous_address, 1, 0, 0, 0],
        );
        if unmapped_write != -3 {
            exit(135);
        }
        let repeated_unmap = rustix_user::syscall(
            rustix_user::SYS_MUNMAP,
            [
                anonymous_address,
                rustix_user::USER_ANONYMOUS_PAGE_BYTES as u64,
                0,
                0,
                0,
                0,
            ],
        );
        if repeated_unmap != -1 {
            exit(139);
        }

        let multi_page = match rustix_user::mmap_region(rustix_user::USER_ANONYMOUS_PAGE_BYTES + 1)
        {
            Ok(region) if region.length() == rustix_user::USER_ANONYMOUS_PAGE_BYTES * 2 => region,
            _ => exit(148),
        };
        let multi_page_address = multi_page.address();
        // SAFETY: mmap_region returns two zeroed, writable pages, and these
        // accesses straddle their boundary while remaining within the mapping.
        unsafe {
            let first = multi_page
                .as_mut_ptr()
                .add(rustix_user::USER_ANONYMOUS_PAGE_BYTES - 1);
            let second = multi_page
                .as_mut_ptr()
                .add(rustix_user::USER_ANONYMOUS_PAGE_BYTES);
            if first.read_volatile() != 0 || second.read_volatile() != 0 {
                exit(149);
            }
            first.write_volatile(0xa5);
            second.write_volatile(0x5a);
            if first.read_volatile() != 0xa5 || second.read_volatile() != 0x5a {
                exit(150);
            }
        }
        let partial_multi_page_unmap = rustix_user::syscall(
            rustix_user::SYS_MUNMAP_REGION,
            [
                multi_page_address,
                rustix_user::USER_ANONYMOUS_PAGE_BYTES as u64,
                0,
                0,
                0,
                0,
            ],
        );
        if partial_multi_page_unmap != -1 {
            exit(154);
        }
        // SAFETY: Rejected partial unmaps must leave the complete region mapped.
        unsafe {
            if (multi_page_address as *const u8)
                .add(rustix_user::USER_ANONYMOUS_PAGE_BYTES - 1)
                .read_volatile()
                != 0xa5
            {
                exit(155);
            }
        }
        if rustix_user::munmap_region(multi_page).is_err() {
            exit(151);
        }
        let stale_multi_page_write = rustix_user::syscall(
            rustix_user::SYS_WRITE,
            [rustix_user::STDOUT, multi_page_address, 1, 0, 0, 0],
        );
        if stale_multi_page_write != -3 {
            exit(152);
        }
        if rustix_user::write_all(rustix_user::STDOUT, MULTI_PAGE_MESSAGE).is_err() {
            exit(153);
        }

        if rustix_user::write_fmt(
            rustix_user::STDOUT,
            format_args!("rustix-init: hello from ring {}\n", 3),
        )
        .is_err()
        {
            exit(121);
        }

        let invalid_write = rustix_user::syscall(
            rustix_user::SYS_WRITE,
            [rustix_user::STDOUT, 0x5000_0000, 1, 0, 0, 0],
        );
        if invalid_write != -3 {
            exit(122);
        }
        if rustix_user::write_all(rustix_user::STDOUT, FAULT_MESSAGE).is_err() {
            exit(123);
        }

        let child_image = match rustix_user::mmap_region(CHILD_IMAGE.len()) {
            Ok(region) => region,
            Err(_) => exit(156),
        };
        // SAFETY: The kernel returned a writable region large enough for the
        // embedded ELF, and both source and destination are valid user mappings.
        unsafe {
            core::ptr::copy_nonoverlapping(
                CHILD_IMAGE.as_ptr(),
                child_image.as_mut_ptr(),
                CHILD_IMAGE.len(),
            );
        }
        let invalid_spawn =
            rustix_user::syscall(rustix_user::SYS_SPAWN, [0x5000_0000, 1, 1, 0, 0, 0]);
        if invalid_spawn != -3 {
            exit(163);
        }
        // SAFETY: The mapping is writable and the kernel must copy the image
        // before parsing; corrupting its ELF magic exercises clean load failure.
        unsafe { child_image.as_mut_ptr().write_volatile(0) };
        let malformed_spawn = {
            let malformed_image =
                unsafe { core::slice::from_raw_parts(child_image.as_mut_ptr(), CHILD_IMAGE.len()) };
            rustix_user::spawn(malformed_image, 2)
        };
        if !matches!(
            malformed_spawn,
            Err(rustix_user::SyscallError::InvalidArgument)
        ) {
            exit(164);
        }
        // SAFETY: The destination remains the same writable user mapping.
        unsafe {
            core::ptr::copy_nonoverlapping(
                CHILD_IMAGE.as_ptr(),
                child_image.as_mut_ptr(),
                CHILD_IMAGE.len(),
            );
        }
        let child_user_bytes =
            unsafe { core::slice::from_raw_parts(child_image.as_mut_ptr(), CHILD_IMAGE.len()) };
        let spawned_pid = match rustix_user::spawn(child_user_bytes, 2) {
            Ok(pid) => pid,
            Err(_) => exit(157),
        };
        let second_spawned_pid = match rustix_user::spawn(child_user_bytes, 2) {
            Ok(pid) if pid != spawned_pid => pid,
            Ok(_) => exit(160),
            Err(error) => {
                let _ = rustix_user::write_fmt(
                    rustix_user::STDOUT,
                    format_args!("rustix-init: second spawn failed: {:?}\n", error),
                );
                exit(162);
            }
        };
        let third_spawned_pid = match rustix_user::spawn(child_user_bytes, 2) {
            Ok(pid) if pid != spawned_pid && pid != second_spawned_pid => pid,
            Ok(_) => exit(165),
            Err(_) => exit(166),
        };
        if !matches!(
            rustix_user::spawn(child_user_bytes, 2),
            Err(rustix_user::SyscallError::OutOfMemory)
        ) {
            exit(167);
        }
        if rustix_user::munmap_region(child_image).is_err() {
            exit(158);
        }
        if rustix_user::write_all(rustix_user::STDOUT, SPAWN_MESSAGE).is_err() {
            exit(159);
        }

        let invalid_wait = rustix_user::syscall(
            rustix_user::SYS_WAIT,
            [spawned_pid, 0x5000_0000, 0, 0, 0, 0],
        );
        if invalid_wait != -3 {
            exit(124);
        }
        let mut wait_status = i32::MIN;
        let waited_pid = match rustix_user::wait(spawned_pid, Some(&mut wait_status)) {
            Ok(pid) => pid,
            Err(_) => exit(125),
        };
        let waited_status = wait_status;
        if waited_pid != spawned_pid || waited_status != 7 {
            exit(125);
        }
        if rustix_user::write_all(rustix_user::STDOUT, WAIT_MESSAGE).is_err() {
            exit(126);
        }
        let mut second_wait_status = i32::MIN;
        match rustix_user::wait(second_spawned_pid, Some(&mut second_wait_status)) {
            Ok(pid) if pid == second_spawned_pid && second_wait_status == 7 => {}
            _ => exit(161),
        }
        let mut third_wait_status = i32::MIN;
        match rustix_user::wait(third_spawned_pid, Some(&mut third_wait_status)) {
            Ok(pid) if pid == third_spawned_pid && third_wait_status == 7 => {}
            _ => exit(168),
        }

        let duplicate_stdout = match rustix_user::dup(rustix_user::STDOUT) {
            Ok(fd) if fd >= 3 => fd,
            _ => exit(140),
        };
        if rustix_user::write_all(duplicate_stdout, b"rustix-init: duplicated stdout works\n")
            .is_err()
        {
            exit(141);
        }
        if rustix_user::close(duplicate_stdout).is_err() {
            exit(142);
        }
        if !matches!(
            rustix_user::write(duplicate_stdout, b"closed"),
            Err(rustix_user::SyscallError::BadFileDescriptor)
        ) {
            exit(143);
        }
        if !matches!(
            rustix_user::dup(duplicate_stdout),
            Err(rustix_user::SyscallError::BadFileDescriptor)
        ) {
            exit(144);
        }
        if !matches!(
            rustix_user::close(duplicate_stdout),
            Err(rustix_user::SyscallError::BadFileDescriptor)
        ) {
            exit(145);
        }

        let values: Vec<u32> = (0..64).collect();
        let boxed = Box::new(values.iter().map(|value| u64::from(*value)).sum::<u64>());
        if *boxed != 2016 || values.len() != 64 {
            exit(146);
        }
        drop(values);
        drop(boxed);
        if rustix_user::write_all(rustix_user::STDOUT, HEAP_MESSAGE).is_err() {
            exit(147);
        }

        // Nested spawn: the spawner is itself a child and spawns grandchildren,
        // reusing bounded slots across five rounds and leaving one orphan.
        let spawner_region = match rustix_user::mmap_region(SPAWNER_IMAGE.len()) {
            Ok(region) => region,
            Err(_) => exit(170),
        };
        // SAFETY: The region is writable and large enough for the embedded ELF.
        unsafe {
            core::ptr::copy_nonoverlapping(
                SPAWNER_IMAGE.as_ptr(),
                spawner_region.as_mut_ptr(),
                SPAWNER_IMAGE.len(),
            );
        }
        let spawner_pid = {
            let bytes = unsafe {
                core::slice::from_raw_parts(spawner_region.as_mut_ptr(), SPAWNER_IMAGE.len())
            };
            match rustix_user::spawn(bytes, 2) {
                Ok(pid) => pid,
                Err(_) => exit(171),
            }
        };
        if rustix_user::munmap_region(spawner_region).is_err() {
            exit(172);
        }
        let mut spawner_status = i32::MIN;
        match rustix_user::wait(spawner_pid, Some(&mut spawner_status)) {
            Ok(pid) if pid == spawner_pid && spawner_status == 9 => {}
            _ => exit(173),
        }
        if rustix_user::write_all(
            rustix_user::STDOUT,
            b"rustix-init: nested spawn and slot reuse verified\n",
        )
        .is_err()
        {
            exit(174);
        }

        // Exec: the tester replaces its own image and exits with status 23.
        let exec_region = match rustix_user::mmap_region(EXEC_IMAGE.len()) {
            Ok(region) => region,
            Err(_) => exit(175),
        };
        // SAFETY: The region is writable and large enough for the embedded ELF.
        unsafe {
            core::ptr::copy_nonoverlapping(
                EXEC_IMAGE.as_ptr(),
                exec_region.as_mut_ptr(),
                EXEC_IMAGE.len(),
            );
        }
        let exec_pid = {
            let bytes =
                unsafe { core::slice::from_raw_parts(exec_region.as_mut_ptr(), EXEC_IMAGE.len()) };
            match rustix_user::spawn(bytes, 2) {
                Ok(pid) => pid,
                Err(_) => exit(176),
            }
        };
        if rustix_user::munmap_region(exec_region).is_err() {
            exit(177);
        }
        let mut exec_status = i32::MIN;
        match rustix_user::wait(exec_pid, Some(&mut exec_status)) {
            Ok(pid) if pid == exec_pid && exec_status == 23 => {}
            _ => exit(178),
        }
        if rustix_user::write_all(
            rustix_user::STDOUT,
            b"rustix-init: exec replacement and old-image reclamation verified\n",
        )
        .is_err()
        {
            exit(179);
        }

        // Standalone SDK sample (Milestone 6 groundwork): the hello payload
        // is built from the `rustix-hello` crate against `librustix`, not
        // from this source file's direct `rustix-user` calls. Spawning,
        // waiting, and checking its distinct exit status proves the SDK
        // application surface end to end through the normal launch path.
        let sdk_region = match rustix_user::mmap_region(SDK_HELLO_IMAGE.len()) {
            Ok(region) => region,
            Err(_) => exit(201),
        };
        // SAFETY: The region is writable and large enough for the embedded ELF.
        unsafe {
            core::ptr::copy_nonoverlapping(
                SDK_HELLO_IMAGE.as_ptr(),
                sdk_region.as_mut_ptr(),
                SDK_HELLO_IMAGE.len(),
            );
        }
        let sdk_pid = {
            let bytes = unsafe {
                core::slice::from_raw_parts(sdk_region.as_mut_ptr(), SDK_HELLO_IMAGE.len())
            };
            match rustix_user::spawn(bytes, 2) {
                Ok(pid) => pid,
                Err(_) => exit(202),
            }
        };
        if rustix_user::munmap_region(sdk_region).is_err() {
            exit(203);
        }
        let mut sdk_status = i32::MIN;
        match rustix_user::wait(sdk_pid, Some(&mut sdk_status)) {
            Ok(pid) if pid == sdk_pid && sdk_status == 24 => {}
            _ => exit(204),
        }
        if rustix_user::write_all(
            rustix_user::STDOUT,
            b"rustix-init: standalone SDK sample spawned, waited, and reaped\n",
        )
        .is_err()
        {
            exit(205);
        }

        // Rustz sample: an x86-64 Rustix ELF produced by the repository's
        // own `rustz` compiler (`crates/rustz`) instead of rustc. The sample
        // checks the language subset it exercises and exits 42 on success.
        #[cfg(rustix_rustz_probe)]
        {
            let rustz_region = match rustix_user::mmap_region(RUSTZ_HELLO_IMAGE.len()) {
                Ok(region) => region,
                Err(_) => exit(271),
            };
            // SAFETY: The region is writable and large enough for the embedded ELF.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    RUSTZ_HELLO_IMAGE.as_ptr(),
                    rustz_region.as_mut_ptr(),
                    RUSTZ_HELLO_IMAGE.len(),
                );
            }
            let rustz_pid = {
                let bytes = unsafe {
                    core::slice::from_raw_parts(rustz_region.as_mut_ptr(), RUSTZ_HELLO_IMAGE.len())
                };
                match rustix_user::spawn(bytes, 2) {
                    Ok(pid) => pid,
                    Err(_) => exit(272),
                }
            };
            if rustix_user::munmap_region(rustz_region).is_err() {
                exit(273);
            }
            let mut rustz_status = i32::MIN;
            match rustix_user::wait(rustz_pid, Some(&mut rustz_status)) {
                Ok(pid) if pid == rustz_pid && rustz_status == 42 => {}
                _ => exit(274),
            }
            if rustix_user::write_all(
                rustix_user::STDOUT,
                b"rustix-init: rustz-compiled sample spawned, waited, and exited 42\n",
            )
            .is_err()
            {
                exit(275);
            }

            // Bounds-check sample: a dynamic out-of-bounds array index must
            // trap (#UD) and terminate the child with status 134 (128 + 6).
            let bounds_region = match rustix_user::mmap_region(RUSTZ_BOUNDS_IMAGE.len()) {
                Ok(region) => region,
                Err(_) => exit(276),
            };
            // SAFETY: The region is writable and large enough for the embedded ELF.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    RUSTZ_BOUNDS_IMAGE.as_ptr(),
                    bounds_region.as_mut_ptr(),
                    RUSTZ_BOUNDS_IMAGE.len(),
                );
            }
            let bounds_pid = {
                let bytes = unsafe {
                    core::slice::from_raw_parts(
                        bounds_region.as_mut_ptr(),
                        RUSTZ_BOUNDS_IMAGE.len(),
                    )
                };
                match rustix_user::spawn(bytes, 2) {
                    Ok(pid) => pid,
                    Err(_) => exit(277),
                }
            };
            if rustix_user::munmap_region(bounds_region).is_err() {
                exit(278);
            }
            let mut bounds_status = i32::MIN;
            match rustix_user::wait(bounds_pid, Some(&mut bounds_status)) {
                Ok(pid) if pid == bounds_pid && bounds_status == 134 => {}
                _ => exit(279),
            }
            if rustix_user::write_all(
                rustix_user::STDOUT,
                b"rustix-init: rustz bounds-check sample trapped with status 134\n",
            )
            .is_err()
            {
                exit(280);
            }
        }

        // Filesystem launch round (ABI v1.3): ensure /usr/bin, write the SDK
        // sample there through open/write (or reuse the persisted file),
        // spawn it by path with argv, spawn it again by executable search,
        // and exec it by path from an execer child. Without a persistent
        // volume (mkdir reports ENOTSUP) the round skips explicitly.
        {
            let path = match core::ffi::CStr::from_bytes_with_nul(SDK_FS_PATH_BYTES) {
                Ok(path) => path,
                Err(_) => exit(206),
            };
            let usr = match core::ffi::CStr::from_bytes_with_nul(b"/usr\0") {
                Ok(path) => path,
                Err(_) => exit(206),
            };
            let usr_bin = match core::ffi::CStr::from_bytes_with_nul(b"/usr/bin\0") {
                Ok(path) => path,
                Err(_) => exit(206),
            };
            let mut volume_ready = true;
            for dir in [usr, usr_bin] {
                match rustix_user::mkdir(dir) {
                    Ok(()) | Err(rustix_user::SyscallError::AlreadyExists) => {}
                    Err(rustix_user::SyscallError::NotSupported) => {
                        volume_ready = false;
                        break;
                    }
                    Err(_) => exit(207),
                }
            }
            if !volume_ready {
                if rustix_user::write_all(rustix_user::STDOUT, SDK_FS_SKIPPED_MESSAGE).is_err() {
                    exit(208);
                }
            } else {
                match rustix_user::open(path, 0) {
                    Ok(fd) => {
                        if rustix_user::close(fd).is_err() {
                            exit(209);
                        }
                        if rustix_user::write_all(rustix_user::STDOUT, SDK_FS_EXISTING_MESSAGE)
                            .is_err()
                        {
                            exit(210);
                        }
                    }
                    Err(rustix_user::SyscallError::NoSuchFileOrDirectory) => {
                        let fd = match rustix_user::open(
                            path,
                            rustix_user::OPEN_FLAG_WRITE
                                | rustix_user::OPEN_FLAG_CREATE
                                | rustix_user::OPEN_FLAG_TRUNCATE,
                        ) {
                            Ok(fd) => fd,
                            Err(_) => exit(211),
                        };
                        let mut offset = 0usize;
                        while offset < SDK_HELLO_IMAGE.len() {
                            let end =
                                (offset + rustix_user::MAX_WRITE_BYTES).min(SDK_HELLO_IMAGE.len());
                            match rustix_user::write(fd, &SDK_HELLO_IMAGE[offset..end]) {
                                Ok(0) => exit(212),
                                Ok(written) => offset += written,
                                Err(_) => exit(212),
                            }
                        }
                        if rustix_user::close(fd).is_err() {
                            exit(213);
                        }
                        if rustix_user::write_all(rustix_user::STDOUT, SDK_FS_WRITTEN_MESSAGE)
                            .is_err()
                        {
                            exit(214);
                        }
                    }
                    Err(_) => exit(215),
                }
                // By-path launch requires execute permission; the file
                // was just created 0644 (or adopted from an older boot).
                if !ensure_executable(path) {
                    exit(269);
                }
                let pid = match rustix_user::spawn_path_argv(
                    path,
                    &["rustix-hello", "from-path"],
                    &["HELLO_FS=1"],
                    2,
                ) {
                    Ok(pid) => pid,
                    Err(_) => exit(216),
                };
                let mut status = i32::MIN;
                match rustix_user::wait(pid, Some(&mut status)) {
                    Ok(waited) if waited == pid && status == 24 => {}
                    _ => exit(217),
                }
                if rustix_user::write_all(rustix_user::STDOUT, SDK_FS_SPAWNED_MESSAGE).is_err() {
                    exit(218);
                }
                let search_name = match core::ffi::CStr::from_bytes_with_nul(b"rustix-hello\0") {
                    Ok(path) => path,
                    Err(_) => exit(219),
                };
                let pid = match rustix_user::spawn_path(search_name, 2) {
                    Ok(pid) => pid,
                    Err(_) => exit(220),
                };
                let mut status = i32::MIN;
                match rustix_user::wait(pid, Some(&mut status)) {
                    Ok(waited) if waited == pid && status == 24 => {}
                    _ => exit(221),
                }
                if rustix_user::write_all(rustix_user::STDOUT, SDK_FS_SEARCHED_MESSAGE).is_err() {
                    exit(222);
                }
                // Exec round: the execer child replaces itself with the
                // installed hello via exec_path_argv and exits 24.
                let exec_region = match rustix_user::mmap_region(HELLO_EXEC_IMAGE.len()) {
                    Ok(region) => region,
                    Err(_) => exit(223),
                };
                // SAFETY: The region is writable and large enough for the ELF.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        HELLO_EXEC_IMAGE.as_ptr(),
                        exec_region.as_mut_ptr(),
                        HELLO_EXEC_IMAGE.len(),
                    );
                }
                let exec_pid = {
                    let bytes = unsafe {
                        core::slice::from_raw_parts(
                            exec_region.as_mut_ptr(),
                            HELLO_EXEC_IMAGE.len(),
                        )
                    };
                    match rustix_user::spawn(bytes, 2) {
                        Ok(pid) => pid,
                        Err(_) => exit(224),
                    }
                };
                if rustix_user::munmap_region(exec_region).is_err() {
                    exit(225);
                }
                let mut status = i32::MIN;
                match rustix_user::wait(exec_pid, Some(&mut status)) {
                    Ok(waited) if waited == exec_pid && status == 24 => {}
                    _ => exit(226),
                }
                if rustix_user::write_all(rustix_user::STDOUT, SDK_FS_EXEC_MESSAGE).is_err() {
                    exit(227);
                }
                // cwd round: chdir into /usr/bin, confirm getcwd, and open
                // the sample by relative path.
                let usr_bin = match core::ffi::CStr::from_bytes_with_nul(b"/usr/bin\0") {
                    Ok(path) => path,
                    Err(_) => exit(228),
                };
                if rustix_user::chdir(usr_bin).is_err() {
                    exit(229);
                }
                let mut cwd_buffer = [0u8; 256];
                match rustix_user::getcwd(&mut cwd_buffer) {
                    Ok(len) if &cwd_buffer[..len] == b"/usr/bin" => {}
                    _ => exit(230),
                }
                let relative = match core::ffi::CStr::from_bytes_with_nul(b"rustix-hello\0") {
                    Ok(path) => path,
                    Err(_) => exit(231),
                };
                match rustix_user::open(relative, 0) {
                    Ok(fd) => {
                        if rustix_user::close(fd).is_err() {
                            exit(232);
                        }
                    }
                    Err(_) => exit(233),
                }
                if rustix_user::write_all(rustix_user::STDOUT, SDK_FS_CHDIR_MESSAGE).is_err() {
                    exit(234);
                }
                // Account/sudo mutation is an explicit disposable-QEMU
                // probe. Normal boots must never create or reset test users.
                #[cfg(rustix_account_sudo_probe)]
                {
                    let userctl_path =
                        match core::ffi::CStr::from_bytes_with_nul(b"/usr/bin/userctl\0") {
                            Ok(path) => path,
                            Err(_) => exit(243),
                        };
                    if !install_embedded_cstr(userctl_path, USERCTL_IMAGE) {
                        exit(244);
                    }
                    let run_userctl = |argv: &[&str]| -> i32 {
                        match rustix_user::spawn_path_argv(userctl_path, argv, &[], 2) {
                            Ok(pid) => {
                                let mut status = i32::MIN;
                                match rustix_user::wait(pid, Some(&mut status)) {
                                    Ok(waited) if waited == pid => status,
                                    _ => -1,
                                }
                            }
                            Err(_) => -1,
                        }
                    };
                    // This credential exists only in the opt-in smoke and is
                    // regenerated for each QEMU run; it is never provisioned
                    // by an ordinary boot.
                    let mut password_bytes = [0u8; 16];
                    let test_password = match account_sudo_test_password(&mut password_bytes) {
                        Some(password) => password,
                        None => exit(245),
                    };
                    let _ = run_userctl(&["userctl", "remove", "alice"]);
                    if run_userctl(&["userctl", "create", "alice", test_password, "admin"]) != 0 {
                        exit(245);
                    }
                    if rustix_user::write_all(
                        rustix_user::STDOUT,
                        b"rustix-init: userctl created account alice\n",
                    )
                    .is_err()
                    {
                        exit(246);
                    }
                    // Snapshot the append-only sudo log length BEFORE this
                    // boot's sudo round, so the audit check below verifies
                    // only lines appended by this round instead of passing
                    // forever on earlier boots' `result=fail`/`result=ok`
                    // lines in the first bufferful. A missing log counts
                    // as 0 bytes (the post-round suffix is then the whole
                    // file); other open/read errors fail the round.
                    let sudo_log_prefix_len = sudo_log_prefix_len();
                    // The sudo child spawned below (the rustix-hello sudo
                    // probe) unconditionally attempts a wrong-password
                    // sudo_exec first and prints its denial before the
                    // correct elevation, so setting this flag at the spawn
                    // (the attempt site in init) means a wrong-password
                    // attempt happens this boot; the audit check requires
                    // a `result=fail` suffix line only when it is set.
                    let hello_path =
                        match core::ffi::CStr::from_bytes_with_nul(b"/usr/bin/rustix-hello\0") {
                            Ok(path) => path,
                            Err(_) => exit(247),
                        };
                    if !install_embedded_cstr(hello_path, HELLO_SUDO_IMAGE) {
                        exit(248);
                    }
                    let wrong_password_attempted = true;
                    let sudo_pid = match rustix_user::spawn_path_argv(
                        hello_path,
                        &["rustix-hello", "alice", test_password],
                        &[],
                        2,
                    ) {
                        Ok(pid) => pid,
                        Err(_) => exit(249),
                    };
                    let mut status = i32::MIN;
                    match rustix_user::wait(sudo_pid, Some(&mut status)) {
                        Ok(waited) if waited == sudo_pid && status == 24 => {}
                        _ => exit(250),
                    }
                    if rustix_user::write_all(
                        rustix_user::STDOUT,
                        b"rustix-init: sudo exec verified\n",
                    )
                    .is_err()
                    {
                        exit(251);
                    }
                    // The sudo round must have audited this boot's attempts
                    // to /var/log/sudo.log, each as
                    // `uid=<n> cmd=<path> result=fail|ok` lines: alice's
                    // successful elevation always, and the wrong-password
                    // failure only when this boot attempted one (see
                    // `wrong_password_attempted` at the spawn above). The
                    // log is append-only across boots, so skip the prefix
                    // captured before the round (in bounded chunks) and
                    // check only the suffix appended by this round;
                    // earlier boots' lines must not satisfy this check.
                    verify_sudo_audit_suffix(sudo_log_prefix_len, wrong_password_attempted);
                }
                // Install the userspace shell where passwd expects it.
                {
                    let shell_path =
                        match core::ffi::CStr::from_bytes_with_nul(b"/usr/bin/rustix-shell\0") {
                            Ok(path) => path,
                            Err(_) => exit(243),
                        };
                    if !install_embedded_cstr(shell_path, SHELL_IMAGE) {
                        exit(244);
                    }
                }
                // Install the command utilities into /usr/bin so the
                // userspace shell finds them through PATH (the shell's
                // ls/cat/cp/mv/mkdir/touch/rm/rmdir are external commands,
                // not builtins, since Milestone 6b utilities). The probe-rustz
                // diagnostic image skips them to keep the embedded rustz
                // compiler within the init carrier limits.
                #[cfg(not(rustix_rustz_probe))]
                if !install_utilities() {
                    exit(252);
                }
                // Pipe + signal round. Neither half may spin-wait for the
                // other process: user tasks only switch cooperatively (a
                // spinning sibling starves its parent), so the writer
                // child exits after writing (parent blocks in wait), and
                // the signal target is killed via its pending bit before
                // the parent blocks in wait for it.
                {
                    let (read_fd, write_fd) = match rustix_user::pipe() {
                        Ok(fds) => fds,
                        Err(_) => exit(255),
                    };
                    let probe_path =
                        match core::ffi::CStr::from_bytes_with_nul(b"/usr/bin/rustix-pipe-probe\0")
                        {
                            Ok(path) => path,
                            Err(_) => exit(255),
                        };
                    if !install_embedded_cstr(probe_path, PIPE_PROBE_IMAGE) {
                        exit(256);
                    }
                    let mut fd_digits = [0u8; 20];
                    let mut fd_len = 0usize;
                    let mut value = write_fd;
                    loop {
                        fd_digits[fd_len] = b'0' + (value % 10) as u8;
                        fd_len += 1;
                        value /= 10;
                        if value == 0 {
                            break;
                        }
                    }
                    fd_digits[..fd_len].reverse();
                    let fd_text = match core::str::from_utf8(&fd_digits[..fd_len]) {
                        Ok(text) => text,
                        Err(_) => exit(255),
                    };
                    // Writer child: writes the marker to the inherited write
                    // end, then exits 7. The parent BLOCKS in wait (the
                    // cooperative scheduler runs the child while the parent
                    // is parked), so no spinning is involved anywhere.
                    let writer_pid = match rustix_user::spawn_path_argv(
                        probe_path,
                        &["rustix-pipe-probe", fd_text],
                        &[],
                        2,
                    ) {
                        Ok(pid) => pid,
                        Err(_) => exit(257),
                    };
                    if rustix_user::close(write_fd).is_err() {
                        exit(258);
                    }
                    let mut writer_status = i32::MIN;
                    match rustix_user::wait(writer_pid, Some(&mut writer_status)) {
                        Ok(waited) if waited == writer_pid && writer_status == 7 => {}
                        _ => exit(259),
                    }
                    // The writer has exited, so its bytes are already
                    // buffered in the pipe; reads succeed immediately. The
                    // bounded retry only guards a broken child.
                    let mut collected = [0u8; 16];
                    let mut collected_len = 0usize;
                    let mut tries = 0u32;
                    while collected_len < 7 {
                        match rustix_user::read(read_fd, &mut collected[collected_len..]) {
                            Ok(0) => {
                                tries += 1;
                                if tries > 5_000_000 {
                                    exit(259);
                                }
                                core::hint::spin_loop();
                            }
                            Ok(read) => collected_len += read,
                            Err(_) => exit(259),
                        }
                    }
                    if &collected[..7] != b"pipe-ok" {
                        exit(259);
                    }
                    if rustix_user::write_all(
                        rustix_user::STDOUT,
                        b"rustix-init: pipe data path verified\n",
                    )
                    .is_err()
                    {
                        exit(260);
                    }
                    // Signal proof: spawn the spinning probe, queue Terminate
                    // (delivered at its next syscall entry, whenever it is
                    // first scheduled), then block in wait for status 143.
                    let sleeper_pid = match rustix_user::spawn_path_argv(
                        probe_path,
                        &["rustix-pipe-probe", "spin"],
                        &[],
                        2,
                    ) {
                        Ok(pid) => pid,
                        Err(_) => exit(261),
                    };
                    if rustix_user::kill(sleeper_pid, rustix_user::Signal::Terminate).is_err() {
                        exit(261);
                    }
                    let mut status = i32::MIN;
                    match rustix_user::wait(sleeper_pid, Some(&mut status)) {
                        Ok(waited) if waited == sleeper_pid && status == 143 => {}
                        _ => exit(262),
                    }
                    // Kill-utility round: spawn the sleep utility (it
                    // parks in the sleep syscall), then run the kill
                    // utility against it. The parent blocks in wait for
                    // the killer first, so neither side spins.
                    #[cfg(not(rustix_rustz_probe))]
                    {
                        let sleep_path =
                            match core::ffi::CStr::from_bytes_with_nul(b"/usr/bin/sleep\0") {
                                Ok(path) => path,
                                Err(_) => exit(264),
                            };
                        let sleeper_pid =
                            match rustix_user::spawn_path_argv(sleep_path, &["sleep", "5"], &[], 2)
                            {
                                Ok(pid) => pid,
                                Err(_) => exit(264),
                            };
                        let mut pid_digits = [0u8; 20];
                        let mut pid_len = 0usize;
                        let mut value = sleeper_pid;
                        loop {
                            pid_digits[pid_len] = b'0' + (value % 10) as u8;
                            pid_len += 1;
                            value /= 10;
                            if value == 0 {
                                break;
                            }
                        }
                        pid_digits[..pid_len].reverse();
                        let pid_text = match core::str::from_utf8(&pid_digits[..pid_len]) {
                            Ok(text) => text,
                            Err(_) => exit(264),
                        };
                        let kill_path =
                            match core::ffi::CStr::from_bytes_with_nul(b"/usr/bin/kill\0") {
                                Ok(path) => path,
                                Err(_) => exit(265),
                            };
                        let killer_pid = match rustix_user::spawn_path_argv(
                            kill_path,
                            &["kill", pid_text],
                            &[],
                            2,
                        ) {
                            Ok(pid) => pid,
                            Err(_) => exit(265),
                        };
                        let mut killer_status = i32::MIN;
                        match rustix_user::wait(killer_pid, Some(&mut killer_status)) {
                            Ok(waited) if waited == killer_pid && killer_status == 0 => {}
                            _ => exit(266),
                        }
                        let mut sleeper_status = i32::MIN;
                        match rustix_user::wait(sleeper_pid, Some(&mut sleeper_status)) {
                            Ok(waited) if waited == sleeper_pid && sleeper_status == 143 => {}
                            _ => exit(267),
                        }
                        if rustix_user::write_all(
                            rustix_user::STDOUT,
                            b"rustix-init: kill utility terminated sleeper\n",
                        )
                        .is_err()
                        {
                            exit(268);
                        }
                    }
                    if rustix_user::close(read_fd).is_err() {
                        exit(263);
                    }
                    if rustix_user::write_all(
                        rustix_user::STDOUT,
                        b"rustix-init: signal delivery verified\n",
                    )
                    .is_err()
                    {
                        exit(263);
                    }
                }
                // Login round (probe-login builds only): as root, set the
                // development password, then spawn the login program, which
                // verifies through the kernel and execs the SDK sample.
                // The interactive smoke supplies username/password on serial.
                if cfg!(rustix_login_probe) {
                    let name = match core::ffi::CStr::from_bytes_with_nul(b"rustix\0") {
                        Ok(path) => path,
                        Err(_) => exit(235),
                    };
                    let password = match core::ffi::CStr::from_bytes_with_nul(b"rustix-dev\0") {
                        Ok(path) => path,
                        Err(_) => exit(235),
                    };
                    if rustix_user::set_password(name, password).is_err() {
                        exit(236);
                    }
                    if rustix_user::write_all(
                        rustix_user::STDOUT,
                        b"rustix-init: account password set for rustix\n",
                    )
                    .is_err()
                    {
                        exit(237);
                    }
                    let login_region = match rustix_user::mmap_region(LOGIN_IMAGE.len()) {
                        Ok(region) => region,
                        Err(_) => exit(238),
                    };
                    // SAFETY: The region is writable and large enough for the ELF.
                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            LOGIN_IMAGE.as_ptr(),
                            login_region.as_mut_ptr(),
                            LOGIN_IMAGE.len(),
                        );
                    }
                    let login_pid = {
                        let bytes = unsafe {
                            core::slice::from_raw_parts(
                                login_region.as_mut_ptr(),
                                LOGIN_IMAGE.len(),
                            )
                        };
                        match rustix_user::spawn(bytes, 2) {
                            Ok(pid) => pid,
                            Err(_) => exit(239),
                        }
                    };
                    if rustix_user::munmap_region(login_region).is_err() {
                        exit(240);
                    }
                    let mut status = i32::MIN;
                    match rustix_user::wait(login_pid, Some(&mut status)) {
                        // Login execs the shell; the interactive session
                        // ends with the shell's `exit` builtin (status 0).
                        Ok(waited) if waited == login_pid && status == 0 => {}
                        _ => exit(241),
                    }
                    if rustix_user::write_all(
                        rustix_user::STDOUT,
                        b"rustix-init: login verified identity and execed SDK sample\n",
                    )
                    .is_err()
                    {
                        exit(242);
                    }
                }
            }
        }

        #[cfg(rustix_rustz_probe)]
        rustz_on_rustix_round();

        fd0_probe_round();

        42
    }
}

/// Install and run the Rustix-targeted `rustz` compiler inside Rustix: write a
/// source file to RWFS, run `rustz input -o output`, then execute the ELF it
/// produced and verify the exit status. Also checks a compile-error source.
#[cfg(rustix_rustz_probe)]
#[inline(never)]
fn rustz_on_rustix_round() {
    let directory =
        match core::ffi::CStr::from_bytes_with_nul(b"/rustz\0") {
            Ok(path) => path,
            Err(_) => exit(281),
        };
    match rustix_user::mkdir(directory) {
        Ok(()) | Err(rustix_user::SyscallError::AlreadyExists) => {}
        Err(rustix_user::SyscallError::NotSupported) => {
            let _ = rustix_user::write_all(
                rustix_user::STDOUT,
                b"rustix-init: rustz on rustix skipped (no persistent volume)\n",
            );
            return;
        }
        Err(_) => exit(281),
    }

    let write_source = |path_bytes: &[u8], source: &[u8]| -> bool {
        let Ok(path) = core::ffi::CStr::from_bytes_with_nul(path_bytes) else {
            return false;
        };
        let flags = rustix_user::OPEN_FLAG_WRITE
            | rustix_user::OPEN_FLAG_CREATE
            | rustix_user::OPEN_FLAG_TRUNCATE;
        let Ok(descriptor) = rustix_user::open(path, flags) else {
            return false;
        };
        let written = rustix_user::write_all(descriptor, source).is_ok();
        let closed = rustix_user::close(descriptor).is_ok();
        written && closed
    };
    if !write_source(RUSTZ_INPUT_PATH, RUSTZ_SOURCE) {
        exit(282);
    }
    if !write_source(RUSTZ_HELPERS_PATH, RUSTZ_HELPERS_SOURCE) {
        exit(295);
    }
    if !write_source(RUSTZ_BAD_INPUT_PATH, RUSTZ_BAD_SOURCE) {
        exit(283);
    }

    let compiler_path = match core::ffi::CStr::from_bytes_with_nul(b"/usr/bin/rustz\0") {
        Ok(path) => path,
        Err(_) => exit(284),
    };
    if !install_embedded_cstr(compiler_path, RUSTZ_COMPILER_IMAGE) {
        exit(285);
    }

    // Compile /rustz/input.rs into /rustz/output, then run the written ELF.
    // The compiler is a recursive-descent pipeline; the generic-heavy sample
    // needs well over 32 KiB of stack, so give it 128 KiB (32 pages).
    let compile_pid = match rustix_user::spawn_path_argv(
        compiler_path,
        &["rustz", "/rustz/input.rs", "-o", "/rustz/output"],
        &[],
        32,
    ) {
        Ok(pid) => pid,
        Err(_) => exit(286),
    };
    let mut compile_status = i32::MIN;
    match rustix_user::wait(compile_pid, Some(&mut compile_status)) {
        Ok(pid) if pid == compile_pid && compile_status == 0 => {}
        _ => exit(287),
    }
    let output_path = match core::ffi::CStr::from_bytes_with_nul(RUSTZ_OUTPUT_PATH) {
        Ok(path) => path,
        Err(_) => exit(288),
    };
    if rustix_user::chmod(output_path, 0o755).is_err() {
        exit(288);
    }
    let run_pid = match rustix_user::spawn_path_argv(output_path, &["rustz-output"], &[], 2) {
        Ok(pid) => pid,
        Err(_) => exit(289),
    };
    let mut run_status = i32::MIN;
    match rustix_user::wait(run_pid, Some(&mut run_status)) {
        Ok(pid) if pid == run_pid && run_status == 42 => {}
        _ => exit(290),
    }
    if rustix_user::write_all(
        rustix_user::STDOUT,
        b"rustix-init: rustz compiled and ran a program on rustix (exit 42)\n",
    )
    .is_err()
    {
        exit(291);
    }

    // Compile-error path: exit status 1 and a rendered diagnostic on stderr.
    let reject_pid = match rustix_user::spawn_path_argv(
        compiler_path,
        &["rustz", "/rustz/bad.rs", "-o", "/rustz/bad-output"],
        &[],
        32,
    ) {
        Ok(pid) => pid,
        Err(_) => exit(292),
    };
    let mut reject_status = i32::MIN;
    match rustix_user::wait(reject_pid, Some(&mut reject_status)) {
        Ok(pid) if pid == reject_pid && reject_status == 1 => {}
        _ => exit(293),
    }
    if rustix_user::write_all(
        rustix_user::STDOUT,
        b"rustix-init: rustz rejected an invalid program on rustix (exit 1)\n",
    )
    .is_err()
    {
        exit(294);
    }
}

/// Install every command utility into `/usr/bin` (byte-compare skip in
/// `install_embedded`). `#[inline(never)]`: the 38-entry table lives in
/// this frame, not in `init_main`'s — the boot init stack is a handful of
/// pages and the table alone pushed it into the guard page.
#[cfg(all(
    not(rustix_fault_probe),
    not(rustix_child_probe),
    not(rustix_spawner_probe),
    not(rustix_exec_probe),
    not(rustix_exec_target_probe),
    not(rustix_pipe_probe)
))]
#[inline(never)]
fn install_utilities() -> bool {
    let utilities: [(&[u8], &[u8]); 39] = [
        (b"/usr/bin/cat\0", CAT_IMAGE),
        (b"/usr/bin/ls\0", LS_IMAGE),
        (b"/usr/bin/mkdir\0", MKDIR_IMAGE),
        (b"/usr/bin/touch\0", TOUCH_IMAGE),
        (b"/usr/bin/cp\0", CP_IMAGE),
        (b"/usr/bin/mv\0", MV_IMAGE),
        (b"/usr/bin/rm\0", RM_IMAGE),
        (b"/usr/bin/rmdir\0", RMDIR_IMAGE),
        (b"/usr/bin/echo\0", ECHO_IMAGE),
        (b"/usr/bin/shutdown\0", SHUTDOWN_IMAGE),
        (b"/usr/bin/reboot\0", REBOOT_IMAGE),
        (b"/usr/bin/sudo\0", SUDO_IMAGE),
        (b"/usr/bin/editt\0", EDITT_IMAGE),
        (b"/usr/bin/head\0", HEAD_IMAGE),
        (b"/usr/bin/tail\0", TAIL_IMAGE),
        (b"/usr/bin/wc\0", WC_IMAGE),
        (b"/usr/bin/grep\0", GREP_IMAGE),
        (b"/usr/bin/find\0", FIND_IMAGE),
        (b"/usr/bin/du\0", DU_IMAGE),
        (b"/usr/bin/stat\0", STAT_IMAGE),
        (b"/usr/bin/chmod\0", CHMOD_IMAGE),
        (b"/usr/bin/cksum\0", CKSUM_IMAGE),
        (b"/usr/bin/sha256sum\0", SHA256SUM_IMAGE),
        (b"/usr/bin/base64\0", BASE64_IMAGE),
        (b"/usr/bin/env\0", ENV_IMAGE),
        (b"/usr/bin/printenv\0", PRINTENV_IMAGE),
        (b"/usr/bin/whoami\0", WHOAMI_IMAGE),
        (b"/usr/bin/id\0", ID_IMAGE),
        (b"/usr/bin/date\0", DATE_IMAGE),
        (b"/usr/bin/uname\0", UNAME_IMAGE),
        (b"/usr/bin/ps\0", PS_IMAGE),
        (b"/usr/bin/kill\0", KILL_IMAGE),
        (b"/usr/bin/test\0", TEST_IMAGE),
        (b"/usr/bin/sleep\0", SLEEP_IMAGE),
        (b"/usr/bin/true\0", TRUE_IMAGE),
        (b"/usr/bin/false\0", FALSE_IMAGE),
        (b"/usr/bin/pwd\0", PWD_IMAGE),
        (b"/usr/bin/diskutil\0", DISKUTIL_IMAGE),
        (b"/usr/bin/[\0", TEST_IMAGE),
    ];
    for (path, image) in utilities {
        if !install_embedded(path, image) {
            let _ = rustix_user::write_all(
                rustix_user::STDOUT,
                b"rustix-init: utility install failed: ",
            );
            let _ = rustix_user::write_all(rustix_user::STDOUT, &path[..path.len() - 1]);
            let _ = rustix_user::write_all(rustix_user::STDOUT, b"\n");
            exit(252);
        }
    }
    true
}

/// Install one embedded payload at a NUL-terminated path, reporting success
/// as a bool for table-driven loops.
///
/// Idempotent: RWFS is append-only with no reclamation, so rewriting
/// identical payload bytes on every boot (a persistent disk survives across
/// boots) burns sectors quadratically and eventually fails with no space —
/// observed in the two-boot sdk-fs smoke after the utilities landed. If the
/// on-disk file already matches the image byte for byte, the install is a
/// no-op instead of a fresh truncate+rewrite.
fn install_embedded(path_bytes: &[u8], image: &[u8]) -> bool {
    let Ok(path) = core::ffi::CStr::from_bytes_with_nul(path_bytes) else {
        return false;
    };
    install_embedded_cstr(path, image)
}

/// [`install_embedded`] for callers that already hold a `CStr` path (the
/// userctl/shell installs, which also spawn through the same path value).
fn install_embedded_cstr(path: &core::ffi::CStr, image: &[u8]) -> bool {
    let installed = if file_matches(path, image) {
        true
    } else {
        write_embedded_file(path, image).is_ok()
    };
    installed && ensure_executable(path)
}

/// Make an installed payload launchable by path: files created through
/// open land 0644, and by-path launch requires execute permission, so
/// chmod 0755 unless the other-execute bit is already set. The metadata
/// gate keeps repeat boots (byte-identical skip) free of a fresh RWFS
/// checkpoint commit per file; pre-existing 0644 installs are repaired
/// on the first boot that runs this.
fn ensure_executable(path: &core::ffi::CStr) -> bool {
    let mut metadata = rustix_user::FileMetadataFull::default();
    match rustix_user::metadata(path, &mut metadata) {
        Ok(()) if metadata.mode & 0o001 != 0 => true,
        _ => rustix_user::chmod(path, 0o755).is_ok(),
    }
}

/// True when the file at `path` exists and its contents equal `image`
/// exactly (same length, same bytes).
fn file_matches(path: &core::ffi::CStr, image: &[u8]) -> bool {
    let Ok(fd) = rustix_user::open(path, 0) else {
        return false;
    };
    let mut offset = 0usize;
    let mut chunk = [0u8; 1024];
    let matches = loop {
        match rustix_user::read(fd, &mut chunk) {
            Ok(0) => break offset == image.len(),
            Ok(read) => {
                if offset + read > image.len() || &chunk[..read] != &image[offset..offset + read] {
                    break false;
                }
                offset += read;
            }
            Err(_) => break false,
        }
    };
    let _ = rustix_user::close(fd);
    matches
}

/// Write an embedded payload to a persistent path via open/write (used to
/// install `/usr/bin/userctl` for the account round).
fn write_embedded_file(
    path: &core::ffi::CStr,
    image: &[u8],
) -> Result<(), rustix_user::SyscallError> {
    let fd = rustix_user::open(
        path,
        rustix_user::OPEN_FLAG_WRITE
            | rustix_user::OPEN_FLAG_CREATE
            | rustix_user::OPEN_FLAG_TRUNCATE,
    )?;
    let mut offset = 0usize;
    let write_result = (|| {
        while offset < image.len() {
            let end = (offset + rustix_user::MAX_WRITE_BYTES).min(image.len());
            match rustix_user::write(fd, &image[offset..end]) {
                Ok(0) => return Err(rustix_user::SyscallError::Io),
                Ok(written) => offset += written,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    })();
    let close_result = rustix_user::close(fd);
    write_result.and(close_result)
}

/// Descriptor-0 round, compiled in only for the interactive fd0 smoke
/// (`probe-fd0-input` feature): announce readiness, then read one line from
/// terminal input and echo it. Other variants never touch fd0, so automated
/// smokes without a sender cannot hang here.
fn fd0_probe_round() {
    if !cfg!(rustix_fd0_probe) {
        return;
    }
    if rustix_user::write_all(
        rustix_user::STDOUT,
        b"rustix-init: reading terminal input on descriptor 0\n",
    )
    .is_err()
    {
        exit(220);
    }
    let mut line = [0u8; 64];
    let mut len = 0usize;
    loop {
        let mut byte = [0u8; 1];
        match rustix_user::read(0, &mut byte) {
            Ok(0) => core::hint::spin_loop(),
            Ok(_) if byte[0] == b'\n' || byte[0] == b'\r' => break,
            Ok(_) => {
                if len < line.len() {
                    line[len] = byte[0];
                    len += 1;
                }
            }
            Err(_) => exit(221),
        }
    }
    let text = match core::str::from_utf8(&line[..len]) {
        Ok(text) => text,
        Err(_) => exit(222),
    };
    if rustix_user::write_fmt(
        rustix_user::STDOUT,
        format_args!("rustix-init: fd0 read: {text}\n"),
    )
    .is_err()
    {
        exit(223);
    }
}

#[cfg(all(rustix_fault_probe, not(rustix_child_probe)))]
fn trigger_user_fault() -> ! {
    #[cfg(rustix_user_fault_ud)]
    // SAFETY: This payload variant deliberately raises user-mode #UD in QEMU.
    unsafe {
        asm!("ud2", options(noreturn));
    }

    #[cfg(rustix_user_fault_page)]
    // SAFETY: The diagnostic process maps one stack page at USER_STACK_BASE;
    // this reads the immediately preceding unmapped guard page from Ring 3.
    unsafe {
        asm!(
            "mov rax, {guard}",
            "mov rax, qword ptr [rax]",
            guard = const USER_STACK_GUARD_ADDRESS,
            out("rax") _,
            options(nostack, readonly)
        );
    }

    #[cfg(rustix_user_fault_gp)]
    // SAFETY: DPL 0 vector 0x20 is intentionally invoked from Ring 3 to trigger
    // #GP before the interrupt handler can run.
    unsafe {
        asm!("int 0x20", options(nomem, nostack));
    }

    #[cfg(rustix_user_fault_de)]
    // SAFETY: The zero divisor deliberately produces user-mode #DE in QEMU.
    unsafe {
        asm!(
            "xor edx, edx",
            "xor eax, eax",
            "xor ecx, ecx",
            "div ecx",
            out("eax") _,
            out("edx") _,
            out("ecx") _,
            options(nostack)
        );
    }

    loop {
        core::hint::spin_loop();
    }
}

#[cfg(rustix_invalid_syscall_return_probe)]
fn trigger_invalid_syscall_return() -> ! {
    // SAFETY: This probe leaves Ring 3 with a canonical but invalid zero RSP,
    // then enters through the privilege-switching syscall gate. The kernel must
    // terminate this process instead of halting the whole machine.
    unsafe {
        asm!(
            "xor rsp, rsp",
            "xor eax, eax",
            "int 0x80",
            options(noreturn, nostack)
        );
    }
}

#[inline]
fn exit(status: i32) -> ! {
    rustix_user::exit(status)
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    rustix_user::panic_exit(info)
}
