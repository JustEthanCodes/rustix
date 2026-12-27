#![no_std]
#![no_main]

//! `userctl` account administration (Milestone 6b).
//!
//! Subcommands (all kernel-enforced root-only operations underneath):
//! - `userctl create <name> <password|-> [admin]` — create an account with
//!   an auto-allocated UID; `-` creates a disabled account. Exits 3 if the
//!   account already exists.
//! - `userctl passwd <name> <password>` — set/replace a password.
//! - `userctl remove <name>` — remove passwd/shadow entries (home kept).
//! - `userctl admin <name> <0|1>` — grant/revoke administrator status.
//!
//! Passwords arrive via argv in this first version (visible to the calling
//! process only; a prompt-based variant is future work alongside `sudo`).

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_userctl_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    let Some(command) = operands.first().copied() else {
        return usage();
    };
    match command {
        "create" => {
            if operands.len() < 3 {
                return usage();
            }
            let password = if operands[2] == "-" {
                None
            } else {
                Some(operands[2])
            };
            let administrator = operands.len() > 3 && operands[3] == "admin";
            match librustix::process::create_account(operands[1], password, 0, administrator) {
                Ok(()) => {
                    let _ = librustix::println!("userctl: created {}", operands[1]);
                    0
                }
                Err(librustix::Error::AlreadyExists) => {
                    let _ = librustix::eprintln!("userctl: account already exists");
                    3
                }
                Err(error) => {
                    let _ = librustix::eprintln!("userctl: create failed: {error}");
                    4
                }
            }
        }
        "passwd" => {
            if operands.len() != 3 {
                return usage();
            }
            match librustix::process::set_password(operands[1], operands[2]) {
                Ok(()) => {
                    let _ = librustix::println!("userctl: password updated for {}", operands[1]);
                    0
                }
                Err(error) => {
                    let _ = librustix::eprintln!("userctl: passwd failed: {error}");
                    4
                }
            }
        }
        "remove" => {
            if operands.len() != 2 {
                return usage();
            }
            match librustix::process::remove_account(operands[1]) {
                Ok(()) => {
                    let _ = librustix::println!("userctl: removed {}", operands[1]);
                    0
                }
                Err(error) => {
                    let _ = librustix::eprintln!("userctl: remove failed: {error}");
                    4
                }
            }
        }
        "admin" => {
            if operands.len() != 3 {
                return usage();
            }
            let administrator = match operands[2] {
                "0" => false,
                "1" => true,
                _ => return usage(),
            };
            match librustix::process::set_account_admin(operands[1], administrator) {
                Ok(()) => {
                    let _ =
                        librustix::println!("userctl: admin={administrator} for {}", operands[1]);
                    0
                }
                Err(error) => {
                    let _ = librustix::eprintln!("userctl: admin failed: {error}");
                    4
                }
            }
        }
        _ => usage(),
    }
}

fn usage() -> i32 {
    let _ = librustix::eprintln!(
        "usage: userctl create <name> <password|-> [admin] | userctl passwd <name> <password> | userctl remove <name> | userctl admin <name> <0|1>"
    );
    2
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}
