//! Host-side command-line driver (requires the `hosted` feature).
//!
//! This module is the only part of the hosted CLI that uses `std`: it adapts
//! `std::fs` and the standard streams to [`crate::cli::DriverIo`] and parses
//! `std::env::args`. All command-line and compilation logic lives in the
//! `no_std` [`crate::cli`] module, which the Rustix-targeted binary reuses
//! with an `int 0x80` syscall-backed implementation.

use std::prelude::v1::*;

use alloc::format;
use std::env;
use std::fs;
use std::string::String;
use std::vec::Vec;

use crate::cli::{self, DriverIo};

pub use crate::cli::USAGE;

/// `DriverIo` backed by `std::fs` and the standard output streams.
struct StdIo;

impl DriverIo for StdIo {
    fn read_file(&mut self, path: &str, out: &mut Vec<u8>) -> Result<(), String> {
        match fs::read(path) {
            Ok(bytes) => {
                out.extend_from_slice(&bytes);
                Ok(())
            }
            Err(error) => Err(format!("{error}")),
        }
    }

    fn write_file(&mut self, path: &str, bytes: &[u8]) -> Result<(), String> {
        fs::write(path, bytes).map_err(|error| format!("{error}"))
    }

    fn write_stdout(&mut self, text: &str) {
        std::print!("{text}");
    }

    fn write_stderr(&mut self, text: &str) {
        std::eprint!("{text}");
    }
}

/// Runs the command-line interface and returns the process exit code.
pub fn run(arguments: Vec<String>) -> i32 {
    let borrowed: Vec<&str> = arguments.iter().map(String::as_str).collect();
    cli::run(&borrowed, &mut StdIo)
}

/// Convenience entry used by the `rustz` binary.
pub fn main() -> i32 {
    run(env::args().skip(1).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_output_strips_known_extension() {
        assert_eq!(cli::default_output("hello.rs"), "hello");
        assert_eq!(cli::default_output("dir/app.rz"), "dir/app");
    }

    #[test]
    fn default_output_appends_out_without_extension() {
        assert_eq!(cli::default_output("hello"), "hello.out");
    }

    #[test]
    fn help_flag_succeeds() {
        assert_eq!(run(vec![String::from("--help")]), 0);
    }

    #[test]
    fn missing_input_is_a_usage_error() {
        assert_eq!(run(Vec::new()), 2);
    }

    #[test]
    fn unknown_option_is_a_usage_error() {
        assert_eq!(run(vec![String::from("--nope")]), 2);
    }

    #[test]
    fn missing_output_path_is_a_usage_error() {
        assert_eq!(run(vec![String::from("in.rs"), String::from("-o")]), 2);
    }
}
