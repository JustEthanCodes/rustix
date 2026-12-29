//! Hand-written lexer for the rustz language subset.
//!
//! The subset is ASCII-only outside string literals and comments. Tokens keep
//! span information for diagnostics; keyword recognition happens here so the
//! parser only deals with [`TokenKind`].
//!
//! Integer literals are stored as [`u64`]; width and signedness are decided by
//! the type checker (`crate::check`).

use alloc::string::String;
use alloc::vec::Vec;

use crate::diag::{Diagnostic, Span};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TokenKind {
    Ident(String),
    /// A lifetime name such as `'a`, `'static`, or `'_`; the `String` holds
    /// the name without the leading quote.
    Lifetime(String),
    Int(u64),
    Str(String),
    Fn,
    Struct,
    Enum,
    Trait,
    Impl,
    Dyn,
    Mod,
    Use,
    Pub,
    Let,
    Mut,
    Const,
    Static,
    If,
    Else,
    While,
    Loop,
    For,
    In,
    Break,
    Continue,
    Return,
    True,
    False,
    As,
    Match,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    ColonColon,
    Semicolon,
    Dot,
    DotDot,
    DotDotEq,
    Arrow,
    FatArrow,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Amp,
    AmpAmp,
    Pipe,
    PipePipe,
    Caret,
    Shl,
    Shr,
    Bang,
    Eq,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    Eof,
}

impl TokenKind {
    /// Short human-readable description used in parser diagnostics.
    pub fn describe(&self) -> &'static str {
        match self {
            TokenKind::Ident(_) => "identifier",
            TokenKind::Lifetime(_) => "lifetime",
            TokenKind::Int(_) => "integer literal",
            TokenKind::Str(_) => "string literal",
            TokenKind::Fn => "`fn`",
            TokenKind::Struct => "`struct`",
            TokenKind::Enum => "`enum`",
            TokenKind::Trait => "`trait`",
            TokenKind::Impl => "`impl`",
            TokenKind::Dyn => "`dyn`",
            TokenKind::Mod => "`mod`",
            TokenKind::Use => "`use`",
            TokenKind::Pub => "`pub`",
            TokenKind::Let => "`let`",
            TokenKind::Mut => "`mut`",
            TokenKind::Const => "`const`",
            TokenKind::Static => "`static`",
            TokenKind::If => "`if`",
            TokenKind::Else => "`else`",
            TokenKind::While => "`while`",
            TokenKind::Loop => "`loop`",
            TokenKind::For => "`for`",
            TokenKind::In => "`in`",
            TokenKind::Break => "`break`",
            TokenKind::Continue => "`continue`",
            TokenKind::Return => "`return`",
            TokenKind::True => "`true`",
            TokenKind::False => "`false`",
            TokenKind::As => "`as`",
            TokenKind::Match => "`match`",
            TokenKind::LParen => "`(`",
            TokenKind::RParen => "`)`",
            TokenKind::LBrace => "`{`",
            TokenKind::RBrace => "`}`",
            TokenKind::LBracket => "`[`",
            TokenKind::RBracket => "`]`",
            TokenKind::Comma => "`,`",
            TokenKind::Colon => "`:`",
            TokenKind::ColonColon => "`::`",
            TokenKind::Semicolon => "`;`",
            TokenKind::Dot => "`.`",
            TokenKind::DotDot => "`..`",
            TokenKind::DotDotEq => "`..=`",
            TokenKind::Arrow => "`->`",
            TokenKind::FatArrow => "`=>`",
            TokenKind::Plus => "`+`",
            TokenKind::Minus => "`-`",
            TokenKind::Star => "`*`",
            TokenKind::Slash => "`/`",
            TokenKind::Percent => "`%`",
            TokenKind::Amp => "`&`",
            TokenKind::AmpAmp => "`&&`",
            TokenKind::Pipe => "`|`",
            TokenKind::PipePipe => "`||`",
            TokenKind::Caret => "`^`",
            TokenKind::Shl => "`<<`",
            TokenKind::Shr => "`>>`",
            TokenKind::Bang => "`!`",
            TokenKind::Eq => "`=`",
            TokenKind::EqEq => "`==`",
            TokenKind::NotEq => "`!=`",
            TokenKind::Lt => "`<`",
            TokenKind::Le => "`<=`",
            TokenKind::Gt => "`>`",
            TokenKind::Ge => "`>=`",
            TokenKind::Eof => "end of file",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

/// Tokenizes one source text, always ending with an [`TokenKind::Eof`] token.
#[cfg(test)]
pub fn lex(source: &str) -> Result<Vec<Token>, Diagnostic> {
    lex_in_file(source, 0)
}

/// Tokenizes `source` tagging every span with `file`.
pub fn lex_in_file(source: &str, file: u32) -> Result<Vec<Token>, Diagnostic> {
    let mut lexer = Lexer {
        source,
        position: 0,
        tokens: Vec::new(),
        file,
    };
    lexer.run()?;
    Ok(lexer.tokens)
}

struct Lexer<'a> {
    source: &'a str,
    position: usize,
    tokens: Vec<Token>,
    file: u32,
}

impl Lexer<'_> {
    fn run(&mut self) -> Result<(), Diagnostic> {
        while let Some(byte) = self.byte() {
            match byte {
                b' ' | b'\t' | b'\r' | b'\n' => self.position += 1,
                b'/' if self.byte_at(1) == Some(b'/') => {
                    while self.byte().is_some_and(|byte| byte != b'\n') {
                        self.position += 1;
                    }
                }
                b'a'..=b'z' | b'A'..=b'Z' | b'_' => self.identifier(),
                b'0'..=b'9' => self.number()?,
                b'"' => self.string()?,
                b'\'' => self.lifetime()?,
                _ => self.punctuation()?,
            }
        }
        let end = self.source.len();
        self.tokens.push(Token {
            kind: TokenKind::Eof,
            span: Span::empty_in_file(self.file, end),
        });
        Ok(())
    }

    fn byte(&self) -> Option<u8> {
        self.source.as_bytes().get(self.position).copied()
    }

    fn byte_at(&self, offset: usize) -> Option<u8> {
        self.source.as_bytes().get(self.position + offset).copied()
    }

    fn push(&mut self, kind: TokenKind, start: usize) {
        self.tokens.push(Token {
            kind,
            span: Span::new_in_file(self.file, start, self.position),
        });
    }

    fn identifier(&mut self) {
        let start = self.position;
        while self
            .byte()
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            self.position += 1;
        }
        let text = &self.source[start..self.position];
        let kind = match text {
            "fn" => TokenKind::Fn,
            "struct" => TokenKind::Struct,
            "enum" => TokenKind::Enum,
            "trait" => TokenKind::Trait,
            "impl" => TokenKind::Impl,
            "dyn" => TokenKind::Dyn,
            "mod" => TokenKind::Mod,
            "use" => TokenKind::Use,
            "pub" => TokenKind::Pub,
            "let" => TokenKind::Let,
            "mut" => TokenKind::Mut,
            "const" => TokenKind::Const,
            "static" => TokenKind::Static,
            "if" => TokenKind::If,
            "else" => TokenKind::Else,
            "while" => TokenKind::While,
            "loop" => TokenKind::Loop,
            "for" => TokenKind::For,
            "in" => TokenKind::In,
            "break" => TokenKind::Break,
            "continue" => TokenKind::Continue,
            "return" => TokenKind::Return,
            "true" => TokenKind::True,
            "false" => TokenKind::False,
            "as" => TokenKind::As,
            "match" => TokenKind::Match,
            _ => TokenKind::Ident(String::from(text)),
        };
        self.push(kind, start);
    }

    fn lifetime(&mut self) -> Result<(), Diagnostic> {
        let start = self.position;
        self.position += 1;
        let name_start = self.position;
        while self
            .byte()
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            self.position += 1;
        }
        if self.position == name_start {
            return Err(Diagnostic::new(
                "expected a lifetime name after `'`",
                Span::new_in_file(self.file, start, self.position),
            ));
        }
        let name = String::from(&self.source[name_start..self.position]);
        self.push(TokenKind::Lifetime(name), start);
        Ok(())
    }

    fn number(&mut self) -> Result<(), Diagnostic> {
        let start = self.position;
        let radix = if self.byte() == Some(b'0') && matches!(self.byte_at(1), Some(b'x' | b'X')) {
            self.position += 2;
            16
        } else {
            10
        };
        let mut value: u64 = 0;
        let mut any_digit = false;
        let mut trailing_underscore = false;
        while let Some(byte) = self.byte() {
            if byte == b'_' {
                self.position += 1;
                trailing_underscore = true;
                continue;
            }
            let digit = match byte {
                b'0'..=b'9' => u64::from(byte - b'0'),
                b'a'..=b'f' => u64::from(byte - b'a') + 10,
                b'A'..=b'F' => u64::from(byte - b'A') + 10,
                _ => break,
            };
            if digit >= radix {
                break;
            }
            any_digit = true;
            trailing_underscore = false;
            value = value
                .checked_mul(radix)
                .and_then(|value| value.checked_add(digit))
                .ok_or_else(|| {
                    Diagnostic::new(
                        "integer literal is too large for `u64`",
                        Span::new_in_file(self.file, start, self.position + 1),
                    )
                })?;
            self.position += 1;
        }
        if trailing_underscore {
            return Err(Diagnostic::new(
                "trailing `_` in integer literal",
                Span::new_in_file(self.file, start, self.position),
            ));
        }
        if !any_digit {
            return Err(Diagnostic::new(
                "expected digits after integer prefix",
                Span::new_in_file(self.file, start, self.position),
            ));
        }
        if self.byte().is_some_and(|byte| byte.is_ascii_alphanumeric()) {
            return Err(Diagnostic::new(
                "invalid suffix on integer literal",
                Span::new_in_file(self.file, start, self.position + 1),
            ));
        }
        self.push(TokenKind::Int(value), start);
        Ok(())
    }

    fn string(&mut self) -> Result<(), Diagnostic> {
        let start = self.position;
        self.position += 1;
        let mut value = String::new();
        loop {
            let Some(character) = self.source[self.position..].chars().next() else {
                return Err(Diagnostic::new(
                    "unterminated string literal",
                    Span::new_in_file(self.file, start, self.source.len()),
                ));
            };
            match character {
                '"' => {
                    self.position += 1;
                    break;
                }
                '\n' => {
                    return Err(Diagnostic::new(
                        "string literal contains a newline; use `\\n`",
                        Span::new_in_file(self.file, start, self.position),
                    ));
                }
                '\\' => {
                    self.position += 1;
                    let escape_start = self.position;
                    let Some(escape) = self.source[self.position..].chars().next() else {
                        return Err(Diagnostic::new(
                            "unterminated string escape",
                            Span::new_in_file(self.file, start, self.source.len()),
                        ));
                    };
                    let decoded = match escape {
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        '0' => '\0',
                        '\\' => '\\',
                        '"' => '"',
                        'x' => {
                            let digits = &self.source[escape_start + 1..];
                            let mut count = 0;
                            while count < 2
                                && digits
                                    .as_bytes()
                                    .get(count)
                                    .is_some_and(u8::is_ascii_hexdigit)
                            {
                                count += 1;
                            }
                            if count != 2 {
                                return Err(Diagnostic::new(
                                    "`\\x` escape needs two hexadecimal digits",
                                    Span::new_in_file(
                                        self.file,
                                        escape_start,
                                        escape_start + 1 + count,
                                    ),
                                ));
                            }
                            let code = u8::from_str_radix(&digits[..2], 16).map_err(|_| {
                                Diagnostic::new(
                                    "invalid `\\x` escape",
                                    Span::new_in_file(self.file, escape_start, escape_start + 3),
                                )
                            })?;
                            if code > 0x7f {
                                return Err(Diagnostic::new(
                                    "`\\x` escape is limited to ASCII (at most `\\x7f`)",
                                    Span::new_in_file(self.file, escape_start, escape_start + 3),
                                ));
                            }
                            self.position += 2;
                            char::from(code)
                        }
                        other => {
                            return Err(Diagnostic::new(
                                alloc::format!("unknown string escape `\\{other}`"),
                                Span::new_in_file(
                                    self.file,
                                    escape_start,
                                    escape_start + other.len_utf8(),
                                ),
                            ));
                        }
                    };
                    self.position += escape.len_utf8();
                    value.push(decoded);
                }
                _ => {
                    self.position += character.len_utf8();
                    value.push(character);
                }
            }
        }
        self.push(TokenKind::Str(value), start);
        Ok(())
    }

    fn punctuation(&mut self) -> Result<(), Diagnostic> {
        let start = self.position;
        let next = self.byte_at(1);
        let kind = match self.byte().expect("caller checked a byte exists") {
            b'(' => self.single(TokenKind::LParen),
            b')' => self.single(TokenKind::RParen),
            b'{' => self.single(TokenKind::LBrace),
            b'}' => self.single(TokenKind::RBrace),
            b'[' => self.single(TokenKind::LBracket),
            b']' => self.single(TokenKind::RBracket),
            b',' => self.single(TokenKind::Comma),
            b':' if next == Some(b':') => {
                self.position += 2;
                TokenKind::ColonColon
            }
            b':' => self.single(TokenKind::Colon),
            b';' => self.single(TokenKind::Semicolon),
            b'.' if next == Some(b'.') => {
                if self.byte_at(2) == Some(b'=') {
                    self.position += 3;
                    TokenKind::DotDotEq
                } else {
                    self.position += 2;
                    TokenKind::DotDot
                }
            }
            b'.' => self.single(TokenKind::Dot),
            b'+' => self.single(TokenKind::Plus),
            b'*' => self.single(TokenKind::Star),
            b'%' => self.single(TokenKind::Percent),
            b'^' => self.single(TokenKind::Caret),
            b'/' => self.single(TokenKind::Slash),
            b'-' if next == Some(b'>') => {
                self.position += 2;
                TokenKind::Arrow
            }
            b'-' => self.single(TokenKind::Minus),
            b'=' if next == Some(b'=') => {
                self.position += 2;
                TokenKind::EqEq
            }
            b'=' if next == Some(b'>') => {
                self.position += 2;
                TokenKind::FatArrow
            }
            b'=' => self.single(TokenKind::Eq),
            b'!' if next == Some(b'=') => {
                self.position += 2;
                TokenKind::NotEq
            }
            b'!' => self.single(TokenKind::Bang),
            b'<' if next == Some(b'=') => {
                self.position += 2;
                TokenKind::Le
            }
            b'<' if next == Some(b'<') => {
                self.position += 2;
                TokenKind::Shl
            }
            b'<' => self.single(TokenKind::Lt),
            b'>' if next == Some(b'=') => {
                self.position += 2;
                TokenKind::Ge
            }
            b'>' if next == Some(b'>') => {
                self.position += 2;
                TokenKind::Shr
            }
            b'>' => self.single(TokenKind::Gt),
            b'&' if next == Some(b'&') => {
                self.position += 2;
                TokenKind::AmpAmp
            }
            b'&' => self.single(TokenKind::Amp),
            b'|' if next == Some(b'|') => {
                self.position += 2;
                TokenKind::PipePipe
            }
            b'|' => self.single(TokenKind::Pipe),
            _ => {
                let character = self.source[start..]
                    .chars()
                    .next()
                    .expect("position is a character boundary");
                return Err(Diagnostic::new(
                    alloc::format!("unexpected character `{character}`"),
                    Span::new_in_file(self.file, start, start + character.len_utf8()),
                ));
            }
        };
        self.tokens.push(Token {
            kind,
            span: Span::new_in_file(self.file, start, self.position),
        });
        Ok(())
    }

    fn single(&mut self, kind: TokenKind) -> TokenKind {
        self.position += 1;
        kind
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn kinds(source: &str) -> Vec<TokenKind> {
        lex(source)
            .expect("source lexes")
            .into_iter()
            .map(|token| token.kind)
            .collect()
    }

    #[test]
    fn lexes_keywords_identifiers_and_literals() {
        assert_eq!(
            kinds("fn main let mut if else while return true false x1 0 42 0x2A \"hi\""),
            vec![
                TokenKind::Fn,
                TokenKind::Ident(String::from("main")),
                TokenKind::Let,
                TokenKind::Mut,
                TokenKind::If,
                TokenKind::Else,
                TokenKind::While,
                TokenKind::Return,
                TokenKind::True,
                TokenKind::False,
                TokenKind::Ident(String::from("x1")),
                TokenKind::Int(0),
                TokenKind::Int(42),
                TokenKind::Int(42),
                TokenKind::Str(String::from("hi")),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn lexes_longest_punctuation() {
        assert_eq!(
            kinds("-> - = == ! != < <= << > >= >> & && | ||"),
            vec![
                TokenKind::Arrow,
                TokenKind::Minus,
                TokenKind::Eq,
                TokenKind::EqEq,
                TokenKind::Bang,
                TokenKind::NotEq,
                TokenKind::Lt,
                TokenKind::Le,
                TokenKind::Shl,
                TokenKind::Gt,
                TokenKind::Ge,
                TokenKind::Shr,
                TokenKind::Amp,
                TokenKind::AmpAmp,
                TokenKind::Pipe,
                TokenKind::PipePipe,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn skips_comments_and_whitespace() {
        assert_eq!(
            kinds("// leading\nfn // trailing\n"),
            vec![TokenKind::Fn, TokenKind::Eof]
        );
    }

    #[test]
    fn lexes_string_escapes() {
        assert_eq!(
            kinds(r#""a\n\t\x41\0\\\"""#),
            vec![TokenKind::Str(String::from("a\n\tA\0\\\"")), TokenKind::Eof]
        );
    }

    #[test]
    fn accepts_underscored_integers() {
        assert_eq!(
            kinds("1_000_000 0xdead_beef"),
            vec![
                TokenKind::Int(1_000_000),
                TokenKind::Int(0xdead_beef),
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn accepts_u64_range_literals() {
        assert_eq!(
            kinds("0xffff_ffff_ffff_ffff"),
            vec![TokenKind::Int(u64::MAX), TokenKind::Eof]
        );
    }

    #[test]
    fn rejects_trailing_underscore_integers() {
        for source in ["1_", "0xdead_", "12_ "] {
            let error = lex(source).expect_err("source is rejected");
            assert!(error.message.contains("trailing `_`"), "{source}");
        }
    }

    #[test]
    fn rejects_oversized_integer() {
        let error = lex("18446744073709551616").unwrap_err();
        assert!(error.message.contains("too large"));
    }

    #[test]
    fn lexes_loop_and_item_keywords() {
        assert_eq!(
            kinds("const static mut loop break continue as"),
            vec![
                TokenKind::Const,
                TokenKind::Static,
                TokenKind::Mut,
                TokenKind::Loop,
                TokenKind::Break,
                TokenKind::Continue,
                TokenKind::As,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn lexes_enum_match_symbols() {
        assert_eq!(
            kinds("enum match :: : => ="),
            vec![
                TokenKind::Enum,
                TokenKind::Match,
                TokenKind::ColonColon,
                TokenKind::Colon,
                TokenKind::FatArrow,
                TokenKind::Eq,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn lexes_array_brackets() {
        assert_eq!(
            kinds("[u8; 4]"),
            vec![
                TokenKind::LBracket,
                TokenKind::Ident(String::from("u8")),
                TokenKind::Semicolon,
                TokenKind::Int(4),
                TokenKind::RBracket,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn lexes_for_in_and_range_tokens() {
        assert_eq!(
            kinds("for i in 0..10 { } for j in 0..=3 { }"),
            vec![
                TokenKind::For,
                TokenKind::Ident(String::from("i")),
                TokenKind::In,
                TokenKind::Int(0),
                TokenKind::DotDot,
                TokenKind::Int(10),
                TokenKind::LBrace,
                TokenKind::RBrace,
                TokenKind::For,
                TokenKind::Ident(String::from("j")),
                TokenKind::In,
                TokenKind::Int(0),
                TokenKind::DotDotEq,
                TokenKind::Int(3),
                TokenKind::LBrace,
                TokenKind::RBrace,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn rejects_integer_suffix() {
        let error = lex("123abc").unwrap_err();
        assert!(error.message.contains("suffix"));
    }

    #[test]
    fn rejects_unterminated_string() {
        let error = lex("\"oops").unwrap_err();
        assert!(error.message.contains("unterminated"));
    }

    #[test]
    fn rejects_unknown_escape() {
        let error = lex(r#""\q""#).unwrap_err();
        assert!(error.message.contains("unknown string escape"));
    }

    #[test]
    fn rejects_non_ascii_source() {
        let error = lex("fn café() {}").unwrap_err();
        assert!(error.message.contains("unexpected character"));
    }

    #[test]
    fn spans_cover_tokens() {
        let tokens = lex("let x = 10;").unwrap();
        assert_eq!(tokens[0].span, Span::new(0, 3));
        assert_eq!(tokens[1].span, Span::new(4, 5));
        assert_eq!(tokens[3].span, Span::new(8, 10));
        assert_eq!(tokens[5].span, Span::empty(11));
    }
}
