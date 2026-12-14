#![no_std]

//! Small, allocation-free command parsing for Rustix's Crabshell.
//!
//! This crate deliberately contains no terminal, filesystem, or kernel code.
//! The same command model can later be driven by a graphical terminal frontend
//! or a userspace process without coupling it to the current serial console.

/// The longest command line accepted by the bootstrap shell, excluding its NUL.
pub const MAX_LINE_LENGTH: usize = 512;

/// Parsed shell operations. The command borrows its path and text from the input
/// line, so parsing needs no allocator and the caller controls all I/O.
/// Subcommands of the explicit volatile-RAM namespace (`ramfs ...`).
/// Ordinary paths default to persistent storage when a volume is mounted;
/// this namespace reaches the retained RamFs backend on purpose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RamfsCommand<'a> {
    Status,
    Ls,
    Cat(&'a str),
    Write { name: &'a str, contents: &'a str },
    Mkdir(&'a str),
    Rm(&'a str),
    Rmdir(&'a str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command<'a> {
    Help,
    Clear,
    Pwd,
    Meminfo,
    Ramfs(RamfsCommand<'a>),
    Ls(Option<&'a str>),
    Cd(&'a str),
    Mkdir(&'a str),
    Touch(&'a str),
    Write {
        path: &'a str,
        contents: &'a str,
    },
    Append {
        path: &'a str,
        contents: &'a str,
    },
    Cp {
        source: &'a str,
        destination: &'a str,
    },
    Mv {
        source: &'a str,
        destination: &'a str,
    },
    Cat(&'a str),
    Rm(&'a str),
    Rmdir(&'a str),
}

/// Errors in command syntax. Unknown command names are reported separately so
/// the caller can echo the original name in its diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    UnknownCommand,
    MissingArgument,
    MissingText,
    TooManyArguments,
    UnterminatedQuote,
    /// A single word exceeded the bounded word buffer in [`split_words`].
    WordTooLong,
}

/// Maximum words [`split_words`] returns.
pub const MAX_WORDS: usize = 32;
/// Maximum bytes in one word returned by [`split_words`].
pub const MAX_WORD_BYTES: usize = 64;

/// Split a command line into words for external program launch, honoring
/// quoting: single quotes group literally (no escapes inside), double
/// quotes group with backslash escaping the next byte, and a backslash
/// outside quotes escapes the next byte (including whitespace and quote
/// characters). Adjacent quoted/unquoted segments concatenate into one
/// word (`a"b c"d` is one word, `ab cd`). Words are copied into the
/// caller-provided storage (quote and escape bytes removed); the returned
/// slices borrow from it. An unterminated quote, more than [`MAX_WORDS`]
/// words, or a word longer than [`MAX_WORD_BYTES`] is an error.
pub fn split_words<'a>(
    line: &str,
    storage: &'a mut [[u8; MAX_WORD_BYTES]; MAX_WORDS],
) -> Result<([&'a str; MAX_WORDS], usize), ParseError> {
    split_words_inner(line, storage, None)
}

/// [`split_words`] plus, per word, whether any segment of the word was
/// quoted (`'...'` or `"..."`). Shell-operator recognition (pipes,
/// redirection) must only trigger on unquoted words, so pipelines are
/// recognized over this tagged split. Backslash-escaped bytes do not
/// count as quoted.
pub fn split_words_tagged<'a>(
    line: &str,
    storage: &'a mut [[u8; MAX_WORD_BYTES]; MAX_WORDS],
    quoted: &mut [bool; MAX_WORDS],
) -> Result<([&'a str; MAX_WORDS], usize), ParseError> {
    split_words_inner(line, storage, Some(quoted))
}

fn split_words_inner<'a>(
    line: &str,
    storage: &'a mut [[u8; MAX_WORD_BYTES]; MAX_WORDS],
    mut quoted: Option<&mut [bool; MAX_WORDS]>,
) -> Result<([&'a str; MAX_WORDS], usize), ParseError> {
    fn push_byte(
        storage: &mut [[u8; MAX_WORD_BYTES]; MAX_WORDS],
        slot: usize,
        len: &mut usize,
        byte: u8,
    ) -> Result<(), ParseError> {
        if *len >= MAX_WORD_BYTES {
            return Err(ParseError::WordTooLong);
        }
        storage[slot][*len] = byte;
        *len += 1;
        Ok(())
    }

    let bytes = line.as_bytes();
    // Word lengths are recorded during the scan; the returned slices are
    // materialized only afterwards, once no mutable borrow of storage is
    // outstanding.
    let mut word_lens = [0usize; MAX_WORDS];
    let mut count = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        while index < bytes.len() && (bytes[index] == b' ' || bytes[index] == b'\t') {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        if count >= MAX_WORDS {
            return Err(ParseError::TooManyArguments);
        }
        let mut len = 0usize;
        let mut word_quoted = false;
        while index < bytes.len() {
            match bytes[index] {
                b' ' | b'\t' => break,
                b'\'' => {
                    word_quoted = true;
                    index += 1;
                    loop {
                        if index >= bytes.len() {
                            return Err(ParseError::UnterminatedQuote);
                        }
                        if bytes[index] == b'\'' {
                            index += 1;
                            break;
                        }
                        push_byte(storage, count, &mut len, bytes[index])?;
                        index += 1;
                    }
                }
                b'"' => {
                    word_quoted = true;
                    index += 1;
                    loop {
                        if index >= bytes.len() {
                            return Err(ParseError::UnterminatedQuote);
                        }
                        match bytes[index] {
                            b'"' => {
                                index += 1;
                                break;
                            }
                            b'\\' if index + 1 < bytes.len() => {
                                index += 1;
                                push_byte(storage, count, &mut len, bytes[index])?;
                                index += 1;
                            }
                            byte => {
                                push_byte(storage, count, &mut len, byte)?;
                                index += 1;
                            }
                        }
                    }
                }
                b'\\' if index + 1 < bytes.len() => {
                    index += 1;
                    push_byte(storage, count, &mut len, bytes[index])?;
                    index += 1;
                }
                byte => {
                    push_byte(storage, count, &mut len, byte)?;
                    index += 1;
                }
            }
        }
        word_lens[count] = len;
        if let Some(quoted) = quoted.as_deref_mut() {
            quoted[count] = word_quoted;
        }
        count += 1;
    }
    let mut words: [&str; MAX_WORDS] = [""; MAX_WORDS];
    for (index, word) in words.iter_mut().enumerate().take(count) {
        // The output borrows storage bytes copied from a valid UTF-8 input
        // with only ASCII quote/escape bytes dropped, so it stays valid.
        *word = core::str::from_utf8(&storage[index][..word_lens[index]]).unwrap_or("");
    }
    Ok((words, count))
}

/// Parse one command line. An empty or whitespace-only line returns `Ok(None)`.
///
/// `write` and `append` accept the remaining text verbatim; wrapping the whole
/// text in matching single or double quotes removes those outer quotes. Escape
/// sequences and quoted paths are intentionally not part of this first grammar.
pub fn parse(line: &str) -> Result<Option<Command<'_>>, ParseError> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }

    let (name, rest) = take_word(line).ok_or(ParseError::MissingArgument)?;
    let command = match name {
        "help" => {
            no_arguments(rest)?;
            Command::Help
        }
        "clear" => {
            no_arguments(rest)?;
            Command::Clear
        }
        "pwd" => {
            no_arguments(rest)?;
            Command::Pwd
        }
        "meminfo" => {
            no_arguments(rest)?;
            Command::Meminfo
        }
        "ramfs" => Command::Ramfs(parse_ramfs_command(rest)?),
        "ls" => Command::Ls(optional_path(rest)?),
        "cd" => Command::Cd(one_path(rest)?),
        "mkdir" => Command::Mkdir(one_path(rest)?),
        "touch" => Command::Touch(one_path(rest)?),
        "write" => {
            let (path, contents) = path_and_text(rest)?;
            Command::Write { path, contents }
        }
        "append" => {
            let (path, contents) = path_and_text(rest)?;
            Command::Append { path, contents }
        }
        "cp" => {
            let (source, destination) = two_paths(rest)?;
            Command::Cp {
                source,
                destination,
            }
        }
        "mv" => {
            let (source, destination) = two_paths(rest)?;
            Command::Mv {
                source,
                destination,
            }
        }
        "cat" => Command::Cat(one_path(rest)?),
        "rm" => Command::Rm(one_path(rest)?),
        "rmdir" => Command::Rmdir(one_path(rest)?),
        _ => return Err(ParseError::UnknownCommand),
    };

    Ok(Some(command))
}

fn parse_ramfs_command(input: &str) -> Result<RamfsCommand<'_>, ParseError> {
    let (operation, rest) = take_word(input).ok_or(ParseError::MissingArgument)?;
    match operation {
        "status" | "info" => {
            no_arguments(rest)?;
            Ok(RamfsCommand::Status)
        }
        "ls" => {
            no_arguments(rest)?;
            Ok(RamfsCommand::Ls)
        }
        "cat" => Ok(RamfsCommand::Cat(one_path(rest)?)),
        "write" => {
            let (name, contents) = path_and_text(rest)?;
            Ok(RamfsCommand::Write { name, contents })
        }
        "mkdir" => Ok(RamfsCommand::Mkdir(one_path(rest)?)),
        "rm" => Ok(RamfsCommand::Rm(one_path(rest)?)),
        "rmdir" => Ok(RamfsCommand::Rmdir(one_path(rest)?)),
        _ => Err(ParseError::UnknownCommand),
    }
}

fn take_word(input: &str) -> Option<(&str, &str)> {
    let input = input.trim_start();
    if input.is_empty() {
        return None;
    }
    let end = input.find(char::is_whitespace).unwrap_or(input.len());
    Some((&input[..end], input[end..].trim_start()))
}

fn no_arguments(rest: &str) -> Result<(), ParseError> {
    if rest.is_empty() {
        Ok(())
    } else {
        Err(ParseError::TooManyArguments)
    }
}

fn optional_path(rest: &str) -> Result<Option<&str>, ParseError> {
    match take_word(rest) {
        None => Ok(None),
        Some((path, rest)) => {
            no_arguments(rest)?;
            Ok(Some(path))
        }
    }
}

fn one_path(rest: &str) -> Result<&str, ParseError> {
    let (path, rest) = take_word(rest).ok_or(ParseError::MissingArgument)?;
    no_arguments(rest)?;
    Ok(path)
}

fn two_paths(rest: &str) -> Result<(&str, &str), ParseError> {
    let (source, rest) = take_word(rest).ok_or(ParseError::MissingArgument)?;
    let (destination, rest) = take_word(rest).ok_or(ParseError::MissingArgument)?;
    no_arguments(rest)?;
    Ok((source, destination))
}

/// Split a `PATH TEXT` command line. Text in quotes is taken verbatim between
/// the first and last bytes (an odd interior quote is not special); escapes are
/// not supported by design. Text not starting with a quote is taken verbatim.
fn path_and_text(rest: &str) -> Result<(&str, &str), ParseError> {
    let (path, text) = take_word(rest).ok_or(ParseError::MissingArgument)?;
    if text.is_empty() {
        return Err(ParseError::MissingText);
    }

    let first = text.as_bytes()[0];
    if first == b'\'' || first == b'"' {
        if text.len() < 2 || text.as_bytes()[text.len() - 1] != first {
            return Err(ParseError::UnterminatedQuote);
        }
        return Ok((path, &text[1..text.len() - 1]));
    }

    Ok((path, text))
}

#[cfg(test)]
mod tests {
    use core::assert_eq;

    use super::{parse, Command, ParseError, RamfsCommand};

    #[test]
    fn blank_lines_are_ignored() {
        assert_eq!(parse(" \t "), Ok(None));
    }

    #[test]
    fn parses_basic_navigation_and_file_commands() {
        assert_eq!(parse("pwd"), Ok(Some(Command::Pwd)));
        assert_eq!(parse("meminfo"), Ok(Some(Command::Meminfo)));
        assert_eq!(
            parse("ramfs status"),
            Ok(Some(Command::Ramfs(RamfsCommand::Status)))
        );
        assert_eq!(
            parse("ramfs ls"),
            Ok(Some(Command::Ramfs(RamfsCommand::Ls)))
        );
        assert_eq!(
            parse("ramfs cat note.txt"),
            Ok(Some(Command::Ramfs(RamfsCommand::Cat("note.txt"))))
        );
        assert_eq!(
            parse("ramfs write note.txt volatile text"),
            Ok(Some(Command::Ramfs(RamfsCommand::Write {
                name: "note.txt",
                contents: "volatile text",
            })))
        );
        // The transitional pfs namespace is gone, not an alias.
        assert_eq!(parse("pfs ls"), Err(ParseError::UnknownCommand));
        assert_eq!(parse("ls /home"), Ok(Some(Command::Ls(Some("/home")))));
        assert_eq!(parse("cd .."), Ok(Some(Command::Cd(".."))));
        assert_eq!(
            parse("mkdir /tmp/work"),
            Ok(Some(Command::Mkdir("/tmp/work")))
        );
        assert_eq!(
            parse("touch note.txt"),
            Ok(Some(Command::Touch("note.txt")))
        );
        assert_eq!(parse("cat note.txt"), Ok(Some(Command::Cat("note.txt"))));
        assert_eq!(
            parse("cp note.txt copy.txt"),
            Ok(Some(Command::Cp {
                source: "note.txt",
                destination: "copy.txt",
            }))
        );
        assert_eq!(
            parse("mv copy.txt saved.txt"),
            Ok(Some(Command::Mv {
                source: "copy.txt",
                destination: "saved.txt",
            }))
        );
    }

    #[test]
    fn write_preserves_spaces_and_strips_outer_quotes() {
        assert_eq!(
            parse("write greeting.txt hello from crabshell"),
            Ok(Some(Command::Write {
                path: "greeting.txt",
                contents: "hello from crabshell",
            }))
        );
        assert_eq!(
            parse("append greeting.txt \" again\""),
            Ok(Some(Command::Append {
                path: "greeting.txt",
                contents: " again",
            }))
        );
        assert_eq!(
            parse("write empty.txt \"\""),
            Ok(Some(Command::Write {
                path: "empty.txt",
                contents: "",
            }))
        );
    }

    #[test]
    fn validates_command_arity_and_text() {
        assert_eq!(parse("cd"), Err(ParseError::MissingArgument));
        assert_eq!(parse("ramfs"), Err(ParseError::MissingArgument));
        assert_eq!(parse("ramfs cat"), Err(ParseError::MissingArgument));
        assert_eq!(parse("ramfs write file"), Err(ParseError::MissingText));
        assert_eq!(parse("pwd now"), Err(ParseError::TooManyArguments));
        assert_eq!(parse("cp only-one"), Err(ParseError::MissingArgument));
        assert_eq!(parse("mv a b c"), Err(ParseError::TooManyArguments));
        assert_eq!(parse("write file"), Err(ParseError::MissingText));
        assert_eq!(
            parse("write file \"unfinished"),
            Err(ParseError::UnterminatedQuote)
        );
        assert_eq!(parse("not-a-command"), Err(ParseError::UnknownCommand));
    }

    #[test]
    fn split_words_splits_plain_and_quoted_words() {
        let mut storage = [[0u8; super::MAX_WORD_BYTES]; super::MAX_WORDS];
        let (words, count) = super::split_words("echo hello world", &mut storage).unwrap();
        assert_eq!(&words[..count], ["echo", "hello", "world"]);

        let mut storage = [[0u8; super::MAX_WORD_BYTES]; super::MAX_WORDS];
        let (words, count) =
            super::split_words("echo \"hello world\" 'single quoted' x", &mut storage).unwrap();
        assert_eq!(
            &words[..count],
            ["echo", "hello world", "single quoted", "x"]
        );

        let mut storage = [[0u8; super::MAX_WORD_BYTES]; super::MAX_WORDS];
        let (words, count) = super::split_words("a\"b c\"d e\\ f \"\"", &mut storage).unwrap();
        assert_eq!(&words[..count], ["ab cd", "e f", ""]);

        let mut storage = [[0u8; super::MAX_WORD_BYTES]; super::MAX_WORDS];
        let (words, count) = super::split_words("\"a\\\"b\" 'a\\b' c\\\\d", &mut storage).unwrap();
        assert_eq!(&words[..count], ["a\"b", "a\\b", "c\\d"]);

        let mut storage = [[0u8; super::MAX_WORD_BYTES]; super::MAX_WORDS];
        let (_, count) = super::split_words("  \t ", &mut storage).unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn split_words_tagged_marks_only_quoted_segments() {
        let mut storage = [[0u8; super::MAX_WORD_BYTES]; super::MAX_WORDS];
        let mut quoted = [false; super::MAX_WORDS];
        let (words, count) = super::split_words_tagged(
            "cat \"a | b\" | grep 'x>y' a\\|b",
            &mut storage,
            &mut quoted,
        )
        .unwrap();
        assert_eq!(&words[..count], ["cat", "a | b", "|", "grep", "x>y", "a|b"]);
        // Only genuinely quoted segments are tagged; the bare `|` that
        // pipeline recognition looks for is not, and neither is the
        // backslash-escaped pipe (it is data, not an operator).
        assert_eq!(&quoted[..count], [false, true, false, false, true, false]);
    }

    #[test]
    fn split_words_rejects_unterminated_quotes_and_overflow() {
        let mut storage = [[0u8; super::MAX_WORD_BYTES]; super::MAX_WORDS];
        assert_eq!(
            super::split_words("echo \"open", &mut storage),
            Err(ParseError::UnterminatedQuote)
        );
        let mut storage = [[0u8; super::MAX_WORD_BYTES]; super::MAX_WORDS];
        assert_eq!(
            super::split_words("echo 'open", &mut storage),
            Err(ParseError::UnterminatedQuote)
        );
        let many = "w ".repeat(super::MAX_WORDS + 1);
        let mut storage = [[0u8; super::MAX_WORD_BYTES]; super::MAX_WORDS];
        assert_eq!(
            super::split_words(&many, &mut storage),
            Err(ParseError::TooManyArguments)
        );
        let long = "x".repeat(super::MAX_WORD_BYTES + 1);
        let mut storage = [[0u8; super::MAX_WORD_BYTES]; super::MAX_WORDS];
        assert_eq!(
            super::split_words(&long, &mut storage),
            Err(ParseError::WordTooLong)
        );
    }
}
