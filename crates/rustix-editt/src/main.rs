#![no_std]
#![no_main]

//! `editt` utility (with the extra `t`, as specified): a nano-style
//! full-screen text editor for the Rustix serial terminal.
//!
//! The terminal is assumed to be ANSI/VT100-like at 80x24 (there is no
//! window-size service yet): row 1 is the header, rows 2–22 are text,
//! row 23 is status, row 24 is the key help. The file is held in one
//! anonymous region (at most just under 1 MiB), edited in place, and
//! written back whole-file on save (CRLF input is normalized to LF).
//!
//! Keys: arrows/Home/End/PgUp/PgDn move; printable bytes, Tab, and Enter
//! insert; Backspace/Delete erase; `^S` saves; `^X` exits (prompting
//! when the buffer is modified); `^W` searches for the next occurrence
//! (wrapping); `^K` cuts the current line and `^U` pastes it back;
//! `^A`/`^E` jump to line start/end; `^C` reports the cursor position.
//! Display is byte-oriented: tabs expand to 8-column stops, other
//! control bytes render as `.`.
//!
//! Installed as `/usr/bin/editt`; exit status is 0 on clean exit, 1 on
//! load failure, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_editt_start);

const WIDTH: usize = 80;
const BODY_ROWS: usize = 21;
const MAX_FILE_BYTES: usize = (1 << 20) - 65_536;
const SLACK_BYTES: usize = 8192;

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    let Some(&path) = operands.first() else {
        let _ = librustix::eprintln!("usage: editt FILE");
        return 2;
    };
    if operands.len() != 1 {
        let _ = librustix::eprintln!("usage: editt FILE");
        return 2;
    }
    let mut editor = match Editor::load(path) {
        Ok(editor) => editor,
        Err(error) => {
            let _ = librustix::eprintln!("editt: {path}: {error}");
            return 1;
        }
    };
    editor.run(path)
}

struct Editor {
    region: librustix::mem::Region,
    len: usize,
    cursor: usize,
    modified: bool,
    first_row: usize,
    hscroll: usize,
    cut: [u8; 1024],
    cut_len: usize,
    status: [u8; 128],
    status_len: usize,
}

impl Editor {
    fn load(path: &str) -> Result<Self, librustix::Error> {
        let size = match librustix::io::stat(path) {
            Ok(metadata) if metadata.is_directory => {
                return Err(librustix::Error::IsDirectory);
            }
            Ok(metadata) => metadata.size as usize,
            Err(librustix::Error::NoSuchFileOrDirectory) => 0,
            Err(error) => return Err(error),
        };
        if size > MAX_FILE_BYTES {
            return Err(librustix::Error::TooBig);
        }
        let mut region = librustix::mem::Region::allocate(size + SLACK_BYTES)?;
        let mut len = 0usize;
        if size > 0 {
            let file = librustix::io::open(path, librustix::io::OpenOptions::new())?;
            let capacity = region.len();
            let mut raw_len = 0usize;
            let read_result: Result<(), librustix::Error> = (|| {
                loop {
                    if raw_len >= capacity {
                        break;
                    }
                    let want = (capacity - raw_len).min(1024);
                    let read = file.read(&mut region.as_mut_slice()[raw_len..raw_len + want])?;
                    if read == 0 {
                        break;
                    }
                    raw_len += read;
                }
                Ok(())
            })();
            let _ = file.close();
            read_result?;
            // Normalize CRLF to LF in place.
            let buffer = region.as_mut_slice();
            let mut write = 0usize;
            let mut read = 0usize;
            while read < raw_len {
                if buffer[read] == b'\r' && read + 1 < raw_len && buffer[read + 1] == b'\n' {
                    read += 1;
                    continue;
                }
                buffer[write] = buffer[read];
                write += 1;
                read += 1;
            }
            len = write;
        }
        Ok(Self {
            region,
            len,
            cursor: 0,
            modified: false,
            first_row: 0,
            hscroll: 0,
            cut: [0; 1024],
            cut_len: 0,
            status: [0; 128],
            status_len: 0,
        })
    }

    fn buffer(&mut self) -> &mut [u8] {
        &mut self.region.as_mut_slice()[..self.len]
    }

    fn capacity(&self) -> usize {
        self.region.len()
    }

    fn set_status(&mut self, text: &str) {
        let len = text.len().min(self.status.len());
        self.status[..len].copy_from_slice(&text.as_bytes()[..len]);
        self.status_len = len;
    }

    fn run(&mut self, path: &str) -> i32 {
        loop {
            self.render(path);
            match read_key() {
                Key::Char(byte) if byte == b'\t' || byte >= 0x20 => {
                    if !self.insert_byte(byte) {
                        self.set_status("buffer full");
                    }
                }
                Key::Enter => {
                    if !self.insert_byte(b'\n') {
                        self.set_status("buffer full");
                    }
                }
                Key::Backspace => self.backspace(),
                Key::Delete => self.delete(),
                Key::Left => self.cursor = self.cursor.saturating_sub(1),
                Key::Right => {
                    if self.cursor < self.len {
                        self.cursor += 1;
                    }
                }
                Key::Up => self.move_vertical(-1),
                Key::Down => self.move_vertical(1),
                Key::Home => {
                    let cursor = self.cursor;
                    self.cursor = line_start(self.buffer(), cursor);
                }
                Key::End => {
                    let cursor = self.cursor;
                    self.cursor = line_end(self.buffer(), cursor);
                }
                Key::PageUp => self.move_vertical(-(BODY_ROWS as i32)),
                Key::PageDown => self.move_vertical(BODY_ROWS as i32),
                Key::CutLine => self.cut_line(),
                Key::Paste => {
                    let mut to_paste = [0u8; 1024];
                    to_paste[..self.cut_len].copy_from_slice(&self.cut[..self.cut_len]);
                    if self.cut_len > 0 && !self.insert_slice(&to_paste[..self.cut_len]) {
                        self.set_status("buffer full");
                    }
                }
                Key::Save => {
                    if self.save(path) {
                        self.set_status("saved");
                    }
                }
                Key::Search => {
                    if let Some((needle, needle_len)) = self.prompt_search() {
                        self.search(&needle[..needle_len]);
                    }
                }
                Key::Exit => {
                    if !self.modified {
                        return 0;
                    }
                    match self.prompt_save_modified() {
                        PromptOutcome::SaveAndExit => {
                            if self.save(path) {
                                return 0;
                            }
                            // Save failed (status set); keep editing.
                        }
                        PromptOutcome::Discard => return 0,
                        PromptOutcome::Cancel => {}
                    }
                }
                Key::Cancel => {
                    let cursor = self.cursor;
                    let (line, col) = line_col(self.buffer(), cursor);
                    let mut message = [0u8; 48];
                    let text = format_into(
                        &mut message,
                        format_args!("Ln {}, Col {}", line + 1, col + 1),
                    );
                    self.set_status(text);
                }
                Key::Ignored | Key::Char(_) => {}
            }
        }
    }

    fn save(&mut self, path: &str) -> bool {
        let result = (|| {
            let file = librustix::io::open(
                path,
                librustix::io::OpenOptions::new()
                    .writable(true)
                    .create(true)
                    .truncate(true),
            )?;
            let write = file.write_all(self.buffer());
            let close = file.close();
            write.and(close)
        })();
        match result {
            Ok(()) => {
                self.modified = false;
                true
            }
            Err(error) => {
                let mut message = [0u8; 96];
                let text = format_into(&mut message, format_args!("save failed: {error}"));
                // Copy out before set_status borrows mutate.
                let mut owned = [0u8; 128];
                owned[..text.len()].copy_from_slice(text.as_bytes());
                self.set_status(core::str::from_utf8(&owned[..text.len()]).unwrap_or(""));
                false
            }
        }
    }

    fn insert_byte(&mut self, byte: u8) -> bool {
        if self.len >= self.capacity() {
            return false;
        }
        let cursor = self.cursor;
        let len = self.len;
        self.region
            .as_mut_slice()
            .copy_within(cursor..len, cursor + 1);
        self.region.as_mut_slice()[cursor] = byte;
        self.len += 1;
        self.cursor += 1;
        self.modified = true;
        true
    }

    fn insert_slice(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return true;
        }
        if self.len + bytes.len() > self.capacity() {
            return false;
        }
        let cursor = self.cursor;
        let len = self.len;
        let buffer = self.region.as_mut_slice();
        buffer.copy_within(cursor..len, cursor + bytes.len());
        buffer[cursor..cursor + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        self.cursor += bytes.len();
        self.modified = true;
        true
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let at = self.cursor - 1;
        let len = self.len;
        self.region.as_mut_slice().copy_within(at + 1..len, at);
        self.len -= 1;
        self.cursor = at;
        self.modified = true;
    }

    fn delete(&mut self) {
        if self.cursor >= self.len {
            return;
        }
        let len = self.len;
        self.region
            .as_mut_slice()
            .copy_within(self.cursor + 1..len, self.cursor);
        self.len -= 1;
        self.modified = true;
    }

    fn move_vertical(&mut self, delta: i32) {
        let cursor = self.cursor;
        let (line, col_bytes) = {
            let buffer = self.buffer();
            let (line, _display_col) = line_col(buffer, cursor);
            let start = line_start(buffer, cursor);
            (line, cursor - start)
        };
        let target_line = (line as i32 + delta).max(0) as usize;
        let buffer_len = self.len;
        let target_start = line_start_n(self.buffer(), target_line, buffer_len);
        let target_end = line_end(self.buffer(), target_start);
        let max_col = target_end - target_start;
        self.cursor = target_start + col_bytes.min(max_col);
    }

    fn cut_line(&mut self) {
        let cursor = self.cursor;
        let (start, end) = {
            let buffer = self.buffer();
            let start = line_start(buffer, cursor);
            let end = if start < buffer.len() {
                // Include the newline when present.
                match buffer[start..].iter().position(|byte| *byte == b'\n') {
                    Some(offset) => start + offset + 1,
                    None => buffer.len(),
                }
            } else {
                start
            };
            (start, end)
        };
        if end > start {
            let take = (end - start).min(self.cut.len());
            self.cut[..take].copy_from_slice(&self.region.as_mut_slice()[start..start + take]);
            self.cut_len = take;
            let len = self.len;
            self.region.as_mut_slice().copy_within(end..len, start);
            self.len -= end - start;
            self.cursor = start;
            self.modified = true;
        }
    }

    fn search(&mut self, needle: &[u8]) {
        if needle.is_empty() {
            return;
        }
        let cursor = self.cursor;
        let buffer = self.buffer();
        let from = (cursor + 1).min(buffer.len());
        let found = buffer[from..]
            .windows(needle.len())
            .position(|window| window == needle)
            .map(|offset| from + offset)
            .or_else(|| {
                buffer[..from]
                    .windows(needle.len())
                    .position(|window| window == needle)
            });
        match found {
            Some(position) => {
                self.cursor = position;
                self.set_status("found");
            }
            None => self.set_status("not found"),
        }
    }

    fn prompt_save_modified(&mut self) -> PromptOutcome {
        let _ = goto_status_row();
        let _ = librustix::io::write_stdout(b"Save modified buffer? (y/n) ");
        match read_key() {
            Key::Char(b'y') | Key::Char(b'Y') => PromptOutcome::SaveAndExit,
            Key::Char(b'n') | Key::Char(b'N') => PromptOutcome::Discard,
            _ => PromptOutcome::Cancel,
        }
    }

    fn prompt_search(&mut self) -> Option<([u8; 128], usize)> {
        let _ = goto_status_row();
        let _ = librustix::io::write_stdout(b"Search: ");
        let mut needle = [0u8; 128];
        let mut len = 0usize;
        loop {
            match read_key() {
                Key::Enter => {
                    return Some((needle, len));
                }
                Key::Backspace => {
                    if len > 0 {
                        len -= 1;
                        let _ = librustix::io::write_stdout(b"\x08 \x08");
                    }
                }
                Key::Char(byte) if byte >= 0x20 && len < needle.len() => {
                    needle[len] = byte;
                    len += 1;
                    let _ = librustix::io::write_stdout(&[byte]);
                }
                Key::Cancel => return None,
                _ => {}
            }
        }
    }

    fn render(&mut self, path: &str) {
        let cursor = self.cursor;
        let (cursor_line, cursor_col) = line_col(self.buffer(), cursor);
        if cursor_line < self.first_row {
            self.first_row = cursor_line;
        }
        if cursor_line >= self.first_row + BODY_ROWS {
            self.first_row = cursor_line + 1 - BODY_ROWS;
        }
        if cursor_col < self.hscroll {
            self.hscroll = cursor_col;
        } else if cursor_col >= self.hscroll + WIDTH - 4 {
            self.hscroll = cursor_col + 5 - WIDTH;
        }
        let _ = librustix::io::write_stdout(b"\x1b[2J\x1b[H");
        // Header (row 1).
        let modified = if self.modified { " [+]" } else { "" };
        let _ = librustix::io::write_stdout(b" editt: ");
        let _ = librustix::io::write_sanitized_stdout(path);
        let _ =
            librustix::io::print_to_stdout(format_args!("  {} bytes{}\r\n", self.len, modified));
        // Body rows.
        let first_row = self.first_row;
        let total_len = self.len;
        let mut line_offset = line_start_n(self.buffer(), first_row, total_len);
        for _row in 0..BODY_ROWS {
            let mut row = [0u8; WIDTH + 16];
            let mut row_len = 0usize;
            let mut col = 0usize;
            while line_offset < total_len && self.region.as_mut_slice()[line_offset] != b'\n' {
                let byte = self.region.as_mut_slice()[line_offset];
                let (width, emit) = display_step(byte, col);
                if col >= self.hscroll && col < self.hscroll + WIDTH - 2 {
                    if byte == b'\t' {
                        let spaces = width.min(self.hscroll + WIDTH - 2 - col);
                        for _ in 0..spaces {
                            row[row_len] = b' ';
                            row_len += 1;
                        }
                        let _ = emit;
                    } else {
                        row[row_len] = emit;
                        row_len += 1;
                    }
                }
                col += width;
                line_offset += 1;
                if col >= self.hscroll + WIDTH - 2 && col >= self.hscroll {
                    // Past the right edge; remaining columns are not shown.
                    // Keep consuming display width only for the cursor line
                    // bookkeeping via line_col, so stop the row here.
                    if line_offset < total_len && self.region.as_mut_slice()[line_offset] != b'\n' {
                        // Fast-forward to line end for this row.
                        while line_offset < total_len
                            && self.region.as_mut_slice()[line_offset] != b'\n'
                        {
                            line_offset += 1;
                        }
                    }
                    break;
                }
            }
            let _ = librustix::io::write_stdout(&row[..row_len]);
            let _ = librustix::io::write_stdout(b"\r\n");
            if line_offset < total_len {
                line_offset += 1; // consume '\n'
            } else {
                break;
            }
        }
        // Status (row 23).
        let _ = librustix::io::print_to_stdout(format_args!(
            "Ln {}, Col {}   ",
            cursor_line + 1,
            cursor_col + 1
        ));
        let _ = librustix::io::write_stdout(&self.status[..self.status_len]);
        let _ = librustix::io::write_stdout(b"\r\n");
        // Help (row 24).
        let _ = librustix::io::write_stdout(
            b"^S Save ^X Exit ^W Search ^K Cut ^U Paste ^A/^E Home/End PgUp/PgDn",
        );
        // Cursor position.
        let cursor_row = cursor_line - self.first_row + 2;
        let cursor_screen_col = (cursor_col - self.hscroll).min(WIDTH - 3) + 1;
        let _ =
            librustix::io::print_to_stdout(format_args!("\x1b[{cursor_row};{cursor_screen_col}H"));
    }
}

enum PromptOutcome {
    SaveAndExit,
    Discard,
    Cancel,
}

fn goto_status_row() -> Result<(), librustix::Error> {
    librustix::io::write_stdout(b"\x1b[23;1H\x1b[K")
}

/// Format into a caller buffer, returning the used prefix as text.
fn format_into<'a>(buffer: &'a mut [u8], arguments: core::fmt::Arguments<'_>) -> &'a str {
    struct ArrayWriter<'a> {
        buffer: &'a mut [u8],
        len: usize,
    }
    impl core::fmt::Write for ArrayWriter<'_> {
        fn write_str(&mut self, text: &str) -> core::fmt::Result {
            let bytes = text.as_bytes();
            if self.len + bytes.len() > self.buffer.len() {
                return Err(core::fmt::Error);
            }
            self.buffer[self.len..self.len + bytes.len()].copy_from_slice(bytes);
            self.len += bytes.len();
            Ok(())
        }
    }
    let mut writer = ArrayWriter { buffer, len: 0 };
    let _ = core::fmt::Write::write_fmt(&mut writer, arguments);
    let used = writer.len;
    core::str::from_utf8(&writer.buffer[..used]).unwrap_or("")
}

/// One terminal keypress (or escape sequence), decoded from raw bytes.
enum Key {
    Char(u8),
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Save,
    Exit,
    CutLine,
    Paste,
    Search,
    Cancel,
    Ignored,
}

fn read_key() -> Key {
    match librustix::io::read_terminal_byte_blocking() {
        0x1b => read_escape(),
        b'\r' | b'\n' => Key::Enter,
        0x7f | 0x08 => Key::Backspace,
        0x01 => Key::Home,
        0x05 => Key::End,
        0x0b => Key::CutLine,
        0x15 => Key::Paste,
        0x13 => Key::Save,
        0x18 => Key::Exit,
        0x17 => Key::Search,
        0x03 => Key::Cancel,
        byte => Key::Char(byte),
    }
}

/// Poll briefly for the next escape-sequence byte (sequences arrive as
/// one burst; a bare ESC times out into `Cancel`).
fn poll_byte() -> Option<u8> {
    let mut byte = [0u8; 1];
    for _ in 0..100_000 {
        if let Ok(1) = librustix::io::read_terminal(&mut byte) {
            return Some(byte[0]);
        }
        core::hint::spin_loop();
    }
    None
}

fn read_escape() -> Key {
    let Some(second) = poll_byte() else {
        return Key::Cancel;
    };
    match second {
        b'[' => {
            let mut params = [0u8; 8];
            let mut param_len = 0usize;
            loop {
                let Some(byte) = poll_byte() else {
                    return Key::Ignored;
                };
                if (0x40..=0x7e).contains(&byte) {
                    return csi_final(&params[..param_len], byte);
                }
                if param_len < params.len() {
                    params[param_len] = byte;
                    param_len += 1;
                }
            }
        }
        b'O' => match poll_byte() {
            Some(b'A') => Key::Up,
            Some(b'B') => Key::Down,
            Some(b'C') => Key::Right,
            Some(b'D') => Key::Left,
            Some(b'H') => Key::Home,
            Some(b'F') => Key::End,
            _ => Key::Ignored,
        },
        _ => Key::Ignored,
    }
}

fn csi_final(params: &[u8], final_byte: u8) -> Key {
    match final_byte {
        b'A' => Key::Up,
        b'B' => Key::Down,
        b'C' => Key::Right,
        b'D' => Key::Left,
        b'H' => Key::Home,
        b'F' => Key::End,
        b'~' => match params {
            b"3" => Key::Delete,
            b"5" => Key::PageUp,
            b"6" => Key::PageDown,
            b"1" | b"7" => Key::Home,
            b"4" | b"8" => Key::End,
            _ => Key::Ignored,
        },
        _ => Key::Ignored,
    }
}

/// Display width and emitted byte for one buffer byte at display `col`
/// (tabs expand to the next multiple of 8; other controls emit `.`).
fn display_step(byte: u8, col: usize) -> (usize, u8) {
    match byte {
        b'\t' => (8 - (col % 8), b' '),
        0x20..=0x7e => (1, byte),
        _ => (1, b'.'),
    }
}

/// (line index, display column) of `position` within `buffer`.
fn line_col(buffer: &[u8], position: usize) -> (usize, usize) {
    let mut line = 0usize;
    let mut col = 0usize;
    for byte in &buffer[..position.min(buffer.len())] {
        if *byte == b'\n' {
            line += 1;
            col = 0;
        } else {
            col += display_step(*byte, col).0;
        }
    }
    (line, col)
}

/// Byte offset of the start of the line containing `position`.
fn line_start(buffer: &[u8], position: usize) -> usize {
    match buffer[..position.min(buffer.len())]
        .iter()
        .rposition(|byte| *byte == b'\n')
    {
        Some(newline) => newline + 1,
        None => 0,
    }
}

/// Byte offset just before the newline of the line containing `position`
/// (or the buffer end).
fn line_end(buffer: &[u8], position: usize) -> usize {
    match buffer[position.min(buffer.len())..]
        .iter()
        .position(|byte| *byte == b'\n')
    {
        Some(offset) => position + offset,
        None => buffer.len(),
    }
}

/// Byte offset of the start of `line` (clamped to `len` past the end).
fn line_start_n(buffer: &[u8], line: usize, len: usize) -> usize {
    if line == 0 {
        return 0;
    }
    let mut seen = 0usize;
    for (index, byte) in buffer[..len].iter().enumerate() {
        if *byte == b'\n' {
            seen += 1;
            if seen == line {
                return index + 1;
            }
        }
    }
    len
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}
