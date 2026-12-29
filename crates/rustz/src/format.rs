//! Compile-time parsing of format strings for the `__format` builtin.
//!
//! Supported grammar:
//! - literal text, with `{{` and `}}` escaping literal braces;
//! - `{}` display (signed/unsigned integers, `bool`, or `str`);
//! - `{:x}` lowercase hexadecimal, `{:X}` uppercase hexadecimal,
//!   `{:b}` binary, `{:o}` octal (integer arguments only; signed values use
//!   the two's-complement bit pattern of their declared width).
//!
//! Width, alignment, precision, and named arguments are not supported.

use alloc::string::String;
use alloc::vec::Vec;

/// One placeholder format specification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FormatSpec {
    Display,
    HexLower,
    HexUpper,
    Binary,
    Octal,
}

impl FormatSpec {
    pub fn text(self) -> &'static str {
        match self {
            FormatSpec::Display => "{}",
            FormatSpec::HexLower => "{:x}",
            FormatSpec::HexUpper => "{:X}",
            FormatSpec::Binary => "{:b}",
            FormatSpec::Octal => "{:o}",
        }
    }
}

/// A literal text piece or a placeholder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FormatSegment {
    Literal(String),
    Placeholder(FormatSpec),
}

/// Splits `text` into literal and placeholder segments.
pub fn parse_format_string(text: &str) -> Result<Vec<FormatSegment>, String> {
    let bytes = text.as_bytes();
    let mut segments = Vec::new();
    let mut literal = String::new();
    let mut position = 0usize;
    while position < bytes.len() {
        match bytes[position] {
            b'{' => {
                if bytes.get(position + 1) == Some(&b'{') {
                    literal.push('{');
                    position += 2;
                    continue;
                }
                if !literal.is_empty() {
                    segments.push(FormatSegment::Literal(core::mem::take(&mut literal)));
                }
                let Some(relative_end) =
                    bytes[position + 1..].iter().position(|byte| *byte == b'}')
                else {
                    return Err(String::from("unterminated `{` placeholder"));
                };
                let content = &text[position + 1..position + 1 + relative_end];
                if content.contains('{') {
                    return Err(String::from("nested `{` inside a placeholder"));
                }
                let spec = match content.strip_prefix(':') {
                    None if content.is_empty() => FormatSpec::Display,
                    None => {
                        return Err(alloc::format!(
                            "unsupported format specifier `{{{content}}}`"
                        ));
                    }
                    Some("") => FormatSpec::Display,
                    Some("x") => FormatSpec::HexLower,
                    Some("X") => FormatSpec::HexUpper,
                    Some("b") => FormatSpec::Binary,
                    Some("o") => FormatSpec::Octal,
                    Some(_) => {
                        return Err(alloc::format!(
                            "unsupported format specifier `{{{content}}}`"
                        ));
                    }
                };
                segments.push(FormatSegment::Placeholder(spec));
                position += relative_end + 2;
            }
            b'}' => {
                if bytes.get(position + 1) == Some(&b'}') {
                    literal.push('}');
                    position += 2;
                    continue;
                }
                return Err(String::from("unmatched `}` in format string"));
            }
            _ => {
                let character = text[position..]
                    .chars()
                    .next()
                    .expect("position is a character boundary");
                literal.push(character);
                position += character.len_utf8();
            }
        }
    }
    if !literal.is_empty() {
        segments.push(FormatSegment::Literal(literal));
    }
    Ok(segments)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn parses_plain_text_as_one_literal() {
        assert_eq!(
            parse_format_string("hello, rustz").unwrap(),
            vec![FormatSegment::Literal(String::from("hello, rustz"))]
        );
        assert_eq!(parse_format_string("").unwrap(), vec![]);
    }

    #[test]
    fn parses_placeholders_and_literals() {
        assert_eq!(
            parse_format_string("a{}b{:x}c").unwrap(),
            vec![
                FormatSegment::Literal(String::from("a")),
                FormatSegment::Placeholder(FormatSpec::Display),
                FormatSegment::Literal(String::from("b")),
                FormatSegment::Placeholder(FormatSpec::HexLower),
                FormatSegment::Literal(String::from("c")),
            ]
        );
    }

    #[test]
    fn parses_all_supported_specs() {
        assert_eq!(
            parse_format_string("{}{:x}{:X}{:b}{:o}").unwrap(),
            vec![
                FormatSegment::Placeholder(FormatSpec::Display),
                FormatSegment::Placeholder(FormatSpec::HexLower),
                FormatSegment::Placeholder(FormatSpec::HexUpper),
                FormatSegment::Placeholder(FormatSpec::Binary),
                FormatSegment::Placeholder(FormatSpec::Octal),
            ]
        );
    }

    #[test]
    fn parses_escaped_braces() {
        assert_eq!(
            parse_format_string("{{}} {} }}").unwrap(),
            vec![
                FormatSegment::Literal(String::from("{} ")),
                FormatSegment::Placeholder(FormatSpec::Display),
                FormatSegment::Literal(String::from(" }")),
            ]
        );
    }

    #[test]
    fn preserves_utf8_and_newlines_in_literals() {
        assert_eq!(
            parse_format_string("héllo\n{}").unwrap(),
            vec![
                FormatSegment::Literal(String::from("héllo\n")),
                FormatSegment::Placeholder(FormatSpec::Display),
            ]
        );
    }

    #[test]
    fn rejects_malformed_format_strings() {
        assert!(parse_format_string("open {")
            .unwrap_err()
            .contains("unterminated"));
        assert!(parse_format_string("close }")
            .unwrap_err()
            .contains("unmatched"));
        assert!(parse_format_string("{:08}")
            .unwrap_err()
            .contains("unsupported format specifier"));
        assert!(parse_format_string("{:d}")
            .unwrap_err()
            .contains("unsupported format specifier"));
        assert!(parse_format_string("{x{y}}")
            .unwrap_err()
            .contains("nested `{`"));
    }
}
