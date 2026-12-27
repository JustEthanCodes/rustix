//! Std-free command-line driver shared by the hosted `rustz` binary and the
//! Rustix-targeted `rustz` binary.
//!
//! The driver parses the command line, reads the input source through a
//! [`DriverIo`] implementation, compiles it with [`crate::compile`], and
//! writes the resulting static ELF. The hosted binary in `driver.rs` supplies
//! a `std::fs` implementation; the Rustix binary (`rustix_main.rs`) supplies
//! one built on the versioned `int 0x80` syscall ABI (`open`, `read`, `write`,
//! `close`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub const USAGE: &str = "\
usage: rustz <input.rs> [-o <output>]

Compiles one Rust source file into a static Rustix ELF executable.
The default output is the input path without its extension, or
<input>.out when the input has no extension.";

/// File and console access required by the driver.
///
/// Implementations must read whole files and write the complete output on
/// success. Errors are human-readable messages appended after the driver's
/// own context.
pub trait DriverIo {
    /// Reads the complete contents of `path` into `out`.
    fn read_file(&mut self, path: &str, out: &mut Vec<u8>) -> Result<(), String>;
    /// Writes `bytes` to `path`, creating or truncating it.
    fn write_file(&mut self, path: &str, bytes: &[u8]) -> Result<(), String>;
    /// Writes informational output (including trailing newlines).
    fn write_stdout(&mut self, text: &str);
    /// Writes diagnostic output (including trailing newlines).
    fn write_stderr(&mut self, text: &str);
}

/// The parsed command line for a compile request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Invocation {
    pub input: String,
    pub output: String,
}

/// Parsed command line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommandLine {
    Help,
    Compile(Invocation),
}

/// Parses arguments (without the program name). Errors carry the message and
/// the process exit code.
pub fn parse_command_line(arguments: &[&str]) -> Result<CommandLine, (String, i32)> {
    let mut input: Option<&str> = None;
    let mut output: Option<&str> = None;
    let mut index = 0;
    while index < arguments.len() {
        let argument = arguments[index];
        match argument {
            "-h" | "--help" => return Ok(CommandLine::Help),
            "-o" | "--output" => {
                index += 1;
                let Some(value) = arguments.get(index) else {
                    return Err((format!("error: `{argument}` needs a path"), 2));
                };
                output = Some(value);
            }
            other if other.starts_with('-') => {
                return Err((format!("error: unknown option `{other}`\n\n{USAGE}"), 2));
            }
            other => {
                if input.is_some() {
                    return Err((format!("error: more than one input file\n\n{USAGE}"), 2));
                }
                input = Some(other);
            }
        }
        index += 1;
    }
    let Some(input) = input else {
        return Err((format!("error: no input file\n\n{USAGE}"), 2));
    };
    let output = match output {
        Some(output) => String::from(output),
        None => default_output(input),
    };
    Ok(CommandLine::Compile(Invocation {
        input: String::from(input),
        output,
    }))
}

/// Default output path: the input without its extension (only a dot in the
/// final path component counts), or `<input>.out` when there is no extension.
pub fn default_output(input: &str) -> String {
    let file_start = input.rfind('/').map_or(0, |index| index + 1);
    match input[file_start..].rfind('.') {
        Some(dot) if dot > 0 => String::from(&input[..file_start + dot]),
        _ => format!("{input}.out"),
    }
}

/// Runs rustz with the given arguments and I/O backend, returning the process
/// exit code (0 success, 1 compile/read/write error, 2 usage error).
pub fn run(arguments: &[&str], io: &mut dyn DriverIo) -> i32 {
    let invocation = match parse_command_line(arguments) {
        Ok(CommandLine::Help) => {
            io.write_stdout(USAGE);
            io.write_stdout("\n");
            return 0;
        }
        Ok(CommandLine::Compile(invocation)) => invocation,
        Err((message, code)) => {
            io.write_stderr(&message);
            io.write_stderr("\n");
            return code;
        }
    };
    let mut bytes = Vec::new();
    if let Err(message) = io.read_file(&invocation.input, &mut bytes) {
        io.write_stderr(&format!(
            "error: cannot read {}: {message}\n",
            invocation.input
        ));
        return 1;
    }
    let source = match core::str::from_utf8(&bytes) {
        Ok(source) => source,
        Err(_) => {
            io.write_stderr(&format!("error: {} is not valid UTF-8\n", invocation.input));
            return 1;
        }
    };
    let base_directory = parent_directory(&invocation.input);
    let mut loaded_files: Vec<(String, String)> = Vec::new();
    let compiled = {
        let mut loader = |path: &str, out: &mut Vec<u8>| -> Result<(), String> {
            io.read_file(path, out)?;
            let text = match core::str::from_utf8(out) {
                Ok(text) => String::from(text),
                Err(_) => String::new(),
            };
            loaded_files.push((String::from(path), text));
            Ok(())
        };
        crate::compile_with_loader(source, base_directory, &mut loader)
    };
    match compiled {
        Ok(image) => {
            if let Err(message) = io.write_file(&invocation.output, &image) {
                io.write_stderr(&format!(
                    "error: cannot write {}: {message}\n",
                    invocation.output
                ));
                return 1;
            }
            io.write_stdout(&format!("{} -> {}\n", invocation.input, invocation.output));
            0
        }
        Err(diagnostic) => {
            let file_id = diagnostic.span.map_or(0, |span| span.file);
            let rendered = if file_id == 0 {
                diagnostic.render(&invocation.input, source)
            } else {
                match loaded_files.get((file_id - 1) as usize) {
                    Some((path, loaded_source)) => diagnostic.render(path, loaded_source),
                    None => diagnostic.render(&invocation.input, source),
                }
            };
            io.write_stderr(&rendered);
            io.write_stderr("\n");
            1
        }
    }
}

/// Directory portion of a path, used as the base for `mod name;` file lookup.
fn parent_directory(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(index) => &path[..index],
        None => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;

    struct MockIo {
        files: BTreeMap<String, Vec<u8>>,
        written: BTreeMap<String, Vec<u8>>,
        stdout: String,
        stderr: String,
        fail_read: bool,
        fail_write: bool,
    }

    impl MockIo {
        fn new() -> Self {
            Self {
                files: BTreeMap::new(),
                written: BTreeMap::new(),
                stdout: String::new(),
                stderr: String::new(),
                fail_read: false,
                fail_write: false,
            }
        }

        fn with_source(source: &str) -> Self {
            let mut io = Self::new();
            io.files
                .insert(String::from("input.rs"), source.as_bytes().to_vec());
            io
        }
    }

    impl DriverIo for MockIo {
        fn read_file(&mut self, path: &str, out: &mut Vec<u8>) -> Result<(), String> {
            if self.fail_read {
                return Err(String::from("simulated read failure"));
            }
            match self.files.get(path) {
                Some(bytes) => {
                    out.extend_from_slice(bytes);
                    Ok(())
                }
                None => Err(String::from("not found")),
            }
        }

        fn write_file(&mut self, path: &str, bytes: &[u8]) -> Result<(), String> {
            if self.fail_write {
                return Err(String::from("simulated write failure"));
            }
            self.written.insert(String::from(path), bytes.to_vec());
            Ok(())
        }

        fn write_stdout(&mut self, text: &str) {
            self.stdout.push_str(text);
        }

        fn write_stderr(&mut self, text: &str) {
            self.stderr.push_str(text);
        }
    }

    #[test]
    fn default_output_strips_extension_or_appends_out() {
        assert_eq!(default_output("hello.rs"), "hello");
        assert_eq!(default_output("dir/app.rz"), "dir/app");
        assert_eq!(default_output("hello"), "hello.out");
        assert_eq!(default_output("dir.with.dot/app"), "dir.with.dot/app.out");
    }

    #[test]
    fn parses_help_and_usage_errors() {
        assert_eq!(parse_command_line(&["--help"]), Ok(CommandLine::Help));
        assert_eq!(parse_command_line(&[]).unwrap_err().1, 2);
        assert_eq!(parse_command_line(&["--nope"]).unwrap_err().1, 2);
        assert_eq!(parse_command_line(&["a.rs", "-o"]).unwrap_err().1, 2);
        assert_eq!(parse_command_line(&["a.rs", "b.rs"]).unwrap_err().1, 2);
    }

    #[test]
    fn compiles_through_mock_io_and_writes_the_elf() {
        let source = "fn main() -> i64 { return 7; }";
        let mut io = MockIo::with_source(source);
        let status = run(&["input.rs", "-o", "output"], &mut io);
        assert_eq!(status, 0);
        assert_eq!(io.stdout, "input.rs -> output\n");
        assert!(io.stderr.is_empty());
        let output = io.written.get("output").expect("output written");
        assert_eq!(&output[0..4], b"\x7fELF");
        assert_eq!(output, &crate::compile(source).expect("compiles"));
    }

    #[test]
    fn default_output_path_is_used_without_o() {
        let mut io = MockIo::new();
        io.files
            .insert(String::from("dir/app.rs"), b"fn main() {}".to_vec());
        let status = run(&["dir/app.rs"], &mut io);
        assert_eq!(status, 0);
        assert!(io.written.contains_key("dir/app"));
    }

    #[test]
    fn reports_compile_errors_with_rendered_diagnostic() {
        let mut io = MockIo::with_source("fn main() {\n    let x = 1 + true;\n}\n");
        let status = run(&["input.rs", "-o", "output"], &mut io);
        assert_eq!(status, 1);
        assert!(io.written.is_empty());
        assert!(io.stderr.contains("error: expected `i64`, found `bool`"));
        assert!(io.stderr.contains(" --> input.rs:2:17"));
        assert!(io.stderr.contains("^^^^"));
    }

    #[test]
    fn reports_read_write_and_utf8_errors() {
        let mut io = MockIo::new();
        assert_eq!(run(&["missing.rs"], &mut io), 1);
        assert!(io.stderr.contains("error: cannot read missing.rs"));

        let mut io = MockIo::with_source("fn main() {}");
        io.fail_read = true;
        assert_eq!(run(&["input.rs"], &mut io), 1);
        assert!(io.stderr.contains("simulated read failure"));

        let mut io = MockIo::with_source("fn main() {}");
        io.fail_write = true;
        assert_eq!(run(&["input.rs", "-o", "out"], &mut io), 1);
        assert!(io
            .stderr
            .contains("error: cannot write out: simulated write failure"));

        let mut io = MockIo::new();
        io.files
            .insert(String::from("bad.rs"), alloc::vec![0xff, 0xfe]);
        assert_eq!(run(&["bad.rs", "-o", "out"], &mut io), 1);
        assert!(io.stderr.contains("not valid UTF-8"));
    }

    #[test]
    fn help_writes_usage_and_succeeds() {
        let mut io = MockIo::new();
        assert_eq!(run(&["--help"], &mut io), 0);
        assert!(io.stdout.contains("usage: rustz <input.rs> [-o <output>]"));
        assert!(io.stderr.is_empty());
    }

    #[test]
    fn compiles_multi_file_modules_through_mock_io() {
        let mut io = MockIo::new();
        io.files.insert(
            String::from("project/main.rs"),
            b"mod util;\nmod outer;\nuse util::Point;\nfn main() -> i64 {\n    let p: Point = util::make(2, 3);\n    return p.x + p.y + outer::value();\n}\n".to_vec(),
        );
        io.files.insert(
            String::from("project/util.rs"),
            b"pub struct Point { pub x: i64, pub y: i64 }\npub fn make(x: i64, y: i64) -> Point { return Point { x, y }; }\n".to_vec(),
        );
        io.files.insert(
            String::from("project/outer.rs"),
            b"mod inner;\npub fn value() -> i64 { return inner::value(); }\n".to_vec(),
        );
        io.files.insert(
            String::from("project/outer/inner.rs"),
            b"pub fn value() -> i64 { return 7; }\n".to_vec(),
        );
        let status = run(&["project/main.rs", "-o", "out"], &mut io);
        assert_eq!(status, 0, "stderr: {}", io.stderr);
        assert_eq!(io.stdout, "project/main.rs -> out\n");
        let output = io.written.get("out").expect("output written");
        assert_eq!(&output[0..4], b"\x7fELF");
    }

    #[test]
    fn reports_missing_module_file_at_declaration() {
        let mut io = MockIo::new();
        io.files.insert(
            String::from("project/main.rs"),
            b"mod missing;\nfn main() {}\n".to_vec(),
        );
        assert_eq!(run(&["project/main.rs", "-o", "out"], &mut io), 1);
        assert!(io
            .stderr
            .contains("error: cannot load module `missing` from `project/missing.rs`: not found"));
        assert!(io.stderr.contains(" --> project/main.rs:1:1"));
        assert!(io.written.is_empty());
    }

    #[test]
    fn renders_module_file_errors_against_the_module_source() {
        let mut io = MockIo::new();
        io.files.insert(
            String::from("project/main.rs"),
            b"mod broken;\nfn main() {}\n".to_vec(),
        );
        io.files.insert(
            String::from("project/broken.rs"),
            b"pub fn value() -> i64 {\n    return true;\n}\n".to_vec(),
        );
        assert_eq!(run(&["project/main.rs", "-o", "out"], &mut io), 1);
        assert!(io.stderr.contains("error: expected `i64`, found `bool`"));
        assert!(io.stderr.contains(" --> project/broken.rs:2:12"));
        assert!(io.stderr.contains("return true;"));

        let mut io = MockIo::new();
        io.files.insert(
            String::from("project/main.rs"),
            b"mod broken;\nfn main() {}\n".to_vec(),
        );
        io.files.insert(
            String::from("project/broken.rs"),
            b"fn value( {\n}\n".to_vec(),
        );
        assert_eq!(run(&["project/main.rs", "-o", "out"], &mut io), 1);
        assert!(io.stderr.contains(" --> project/broken.rs:1:"));
    }
}
