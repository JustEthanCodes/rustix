//! Source spans and user-facing diagnostics.
//!
//! Spans are half-open byte ranges into one source text, tagged with a file
//! id (0 for the root input file, 1.. for loaded module files). A diagnostic
//! keeps the message and an optional span so the host driver can render it
//! against the file it came from.

use alloc::format;
use alloc::string::String;

/// A half-open byte range `[start, end)` into the source text of file `file`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    /// Source file identifier: 0 is the root input, 1+ are loaded modules.
    pub file: u32,
}

impl Span {
    /// Creates a span in the root source file (file id 0).
    pub const fn new(start: usize, end: usize) -> Self {
        Self {
            start,
            end,
            file: 0,
        }
    }

    pub const fn new_in_file(file: u32, start: usize, end: usize) -> Self {
        Self { start, end, file }
    }

    pub const fn empty(at: usize) -> Self {
        Self::new(at, at)
    }

    pub const fn empty_in_file(file: u32, at: usize) -> Self {
        Self::new_in_file(file, at, at)
    }

    /// The smallest span covering both ranges (keeping this span's file id).
    pub const fn cover(self, other: Span) -> Span {
        Span::new_in_file(self.file, self.start, other.end)
    }

    /// Returns this span with a different file id.
    pub const fn with_file(self, file: u32) -> Span {
        Span::new_in_file(file, self.start, self.end)
    }
}

/// A compile error with an optional source location.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    pub message: String,
    pub span: Option<Span>,
}

impl Diagnostic {
    pub fn new(message: impl Into<String>, span: Span) -> Self {
        Self {
            message: message.into(),
            span: Some(span),
        }
    }

    pub fn without_span(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            span: None,
        }
    }

    /// Prepends context to the message, keeping the span.
    pub fn with_message_prefix(mut self, prefix: &str) -> Self {
        self.message = format!("{prefix}{}", self.message);
        self
    }

    /// Renders the diagnostic with a file/line/column header and a caret line.
    pub fn render(&self, filename: &str, source: &str) -> String {
        let mut out = format!("error: {}", self.message);
        let Some(span) = self.span else {
            return out;
        };
        let mut start = span.start.min(source.len());
        while start > 0 && !source.is_char_boundary(start) {
            start -= 1;
        }
        let line_start = source[..start].rfind('\n').map_or(0, |index| index + 1);
        let line_number = source[..start].matches('\n').count() + 1;
        // Column and caret width are counted in characters so multi-byte
        // UTF-8 earlier on the line does not misalign the caret.
        let column = source[line_start..start].chars().count() + 1;
        let line_end = source[start..]
            .find('\n')
            .map_or(source.len(), |index| start + index);
        let line = &source[line_start..line_end];
        let mut end = span.end.clamp(start + 1, line_end.max(start + 1));
        while end > start && !source.is_char_boundary(end) {
            end -= 1;
        }
        let underline = source[start..end].chars().count().max(1);
        out.push_str(&format!(
            "\n --> {filename}:{line_number}:{column}\n  |\n{line_number} | {line}\n  | {}{}",
            " ".repeat(column - 1),
            "^".repeat(underline),
        ));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_span_on_second_line() {
        let source = "fn main() {\n    let x = 1 + true;\n}\n";
        // "true" starts at byte 28: 12 bytes for line 1, 16 for the prefix on line 2.
        let diagnostic = Diagnostic::new("expected `i64`, found `bool`", Span::new(28, 32));
        let rendered = diagnostic.render("demo.rs", source);
        assert!(rendered.starts_with("error: expected `i64`, found `bool`\n"));
        assert!(rendered.contains(" --> demo.rs:2:17"));
        assert!(rendered.contains("2 |     let x = 1 + true;"));
        assert!(rendered.contains("^^^^"));
    }

    #[test]
    fn renders_span_at_end_of_file() {
        let source = "fn main() {";
        let diagnostic = Diagnostic::new("expected `}`", Span::empty(source.len()));
        let rendered = diagnostic.render("demo.rs", source);
        assert!(rendered.contains(" --> demo.rs:1:12"));
        assert!(rendered.contains("^"));
    }

    #[test]
    fn aligns_caret_with_multibyte_characters() {
        // "éé 1 + true": `true` starts at byte 9 but character column 8.
        let source = "éé 1 + true";
        let diagnostic = Diagnostic::new("expected integer", Span::new(9, 13));
        let rendered = diagnostic.render("demo.rs", source);
        assert!(rendered.contains(" --> demo.rs:1:8"));
        assert!(rendered.contains("\n  |        ^^^^"));
    }

    #[test]
    fn renders_diagnostic_without_span() {
        let rendered = Diagnostic::without_span("no entry point").render("demo.rs", "");
        assert_eq!(rendered, "error: no entry point");
    }
}
