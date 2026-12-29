#![no_std]
#![no_main]

//! `base64` utility: encode file operands to standard base64 on stdout
//! (76-column wrapped, like coreutils), or decode with `-d`/`--decode`.
//! Decoding ignores whitespace and requires canonical padding.
//! Installed as `/usr/bin/base64`; exit status is 0 on success, 1 if any
//! operand failed or input was invalid, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_base64_start);

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    let mut decode = false;
    let mut index = 0usize;
    while index < operands.len() {
        match operands[index] {
            "-d" | "--decode" => {
                decode = true;
                index += 1;
            }
            "--" => {
                index += 1;
                break;
            }
            other if other.starts_with('-') && other.len() > 1 => {
                let _ = librustix::eprintln!("base64: invalid option '{other}'");
                return 2;
            }
            _ => break,
        }
    }
    let files = &operands[index..];
    if files.is_empty() {
        let _ = librustix::eprintln!("base64: usage: base64 [-d] FILE...");
        return 2;
    }
    let mut status = 0;
    for path in files {
        let result = if decode {
            decode_file(path)
        } else {
            encode_file(path)
        };
        if let Err(error) = result {
            let _ = librustix::eprintln!("base64: {path}: {error}");
            status = 1;
        }
    }
    status
}

fn encode_file(path: &str) -> Result<(), librustix::Error> {
    if librustix::io::stat(path)?.is_directory {
        return Err(librustix::Error::IsDirectory);
    }
    let file = librustix::io::open(path, librustix::io::OpenOptions::new())?;
    let result = (|| {
        let mut encoder = Encoder {
            leftover: [0; 3],
            leftover_len: 0,
            column: 0,
            wrote_any: false,
        };
        let mut chunk = [0u8; 1024];
        loop {
            let read = file.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            encoder.push(&chunk[..read])?;
        }
        encoder.finish()
    })();
    let _ = file.close();
    result
}

struct Encoder {
    leftover: [u8; 3],
    leftover_len: usize,
    column: usize,
    wrote_any: bool,
}

impl Encoder {
    fn emit_char(&mut self, ch: u8) -> Result<(), librustix::Error> {
        librustix::io::write_stdout(&[ch])?;
        self.wrote_any = true;
        self.column += 1;
        if self.column == 76 {
            librustix::io::write_stdout(b"\n")?;
            self.column = 0;
        }
        Ok(())
    }

    fn emit_triple(&mut self, bytes: [u8; 3]) -> Result<(), librustix::Error> {
        let n = (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2]);
        for shift in [18, 12, 6, 0] {
            self.emit_char(ALPHABET[((n >> shift) & 63) as usize])?;
        }
        Ok(())
    }

    fn push(&mut self, mut data: &[u8]) -> Result<(), librustix::Error> {
        // Top up a carried partial triple first.
        while self.leftover_len > 0 && self.leftover_len < 3 && !data.is_empty() {
            self.leftover[self.leftover_len] = data[0];
            self.leftover_len += 1;
            data = &data[1..];
            if self.leftover_len == 3 {
                self.emit_triple(self.leftover)?;
                self.leftover_len = 0;
            }
        }
        while data.len() >= 3 {
            self.emit_triple([data[0], data[1], data[2]])?;
            data = &data[3..];
        }
        for byte in data {
            self.leftover[self.leftover_len] = *byte;
            self.leftover_len += 1;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(), librustix::Error> {
        match self.leftover_len {
            0 => {}
            1 => {
                let b = self.leftover[0];
                self.emit_char(ALPHABET[(b >> 2) as usize])?;
                self.emit_char(ALPHABET[((b & 0x3) << 4) as usize])?;
                self.emit_char(b'=')?;
                self.emit_char(b'=')?;
            }
            2 => {
                let n = (u32::from(self.leftover[0]) << 8) | u32::from(self.leftover[1]);
                self.emit_char(ALPHABET[((n >> 10) & 63) as usize])?;
                self.emit_char(ALPHABET[((n >> 4) & 63) as usize])?;
                self.emit_char(ALPHABET[((n & 0xf) << 2) as usize])?;
                self.emit_char(b'=')?;
            }
            _ => return Err(librustix::Error::InvalidArgument),
        }
        if self.wrote_any && self.column != 0 {
            librustix::io::write_stdout(b"\n")?;
        }
        Ok(())
    }
}

fn decode_file(path: &str) -> Result<(), librustix::Error> {
    if librustix::io::stat(path)?.is_directory {
        return Err(librustix::Error::IsDirectory);
    }
    let file = librustix::io::open(path, librustix::io::OpenOptions::new())?;
    let result = (|| {
        let mut decoder = Decoder {
            values: [0; 4],
            count: 0,
            finished: false,
        };
        let mut chunk = [0u8; 1024];
        loop {
            let read = file.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            decoder.push(&chunk[..read])?;
        }
        decoder.finish()
    })();
    let _ = file.close();
    result
}

struct Decoder {
    values: [i32; 4],
    count: usize,
    finished: bool,
}

impl Decoder {
    fn push(&mut self, data: &[u8]) -> Result<(), librustix::Error> {
        for byte in data {
            match *byte {
                b' ' | b'\t' | b'\n' | b'\r' => continue,
                b'=' => self.push_pad()?,
                other => {
                    if self.finished {
                        return Err(librustix::Error::InvalidArgument);
                    }
                    let value = decode_value(other).ok_or(librustix::Error::InvalidArgument)?;
                    if self.count == 3 && self.values[2] < 0 {
                        // Data after a padding marker inside this group.
                        return Err(librustix::Error::InvalidArgument);
                    }
                    self.values[self.count] = value;
                    self.count += 1;
                    if self.count == 4 {
                        self.flush_group()?;
                    }
                }
            }
        }
        Ok(())
    }

    fn push_pad(&mut self) -> Result<(), librustix::Error> {
        if self.finished {
            return Err(librustix::Error::InvalidArgument);
        }
        match self.count {
            2 => {
                self.values[2] = -1;
                self.count = 3;
                Ok(())
            }
            3 if self.values[2] < 0 => {
                // Second pad: one output byte from the first two values.
                let byte = ((self.values[0] << 2) | (self.values[1] >> 4)) as u8;
                librustix::io::write_stdout(&[byte])?;
                self.count = 0;
                self.finished = true;
                Ok(())
            }
            3 => {
                let n = (self.values[0] << 10) | (self.values[1] << 4) | (self.values[2] >> 2);
                librustix::io::write_stdout(&[(n >> 8) as u8, n as u8])?;
                self.count = 0;
                self.finished = true;
                Ok(())
            }
            _ => Err(librustix::Error::InvalidArgument),
        }
    }

    fn flush_group(&mut self) -> Result<(), librustix::Error> {
        let n = (self.values[0] << 18)
            | (self.values[1] << 12)
            | (self.values[2] << 6)
            | self.values[3];
        librustix::io::write_stdout(&[(n >> 16) as u8, (n >> 8) as u8, n as u8])?;
        self.count = 0;
        Ok(())
    }

    fn finish(self) -> Result<(), librustix::Error> {
        if !self.finished && self.count != 0 {
            return Err(librustix::Error::InvalidArgument);
        }
        Ok(())
    }
}

fn decode_value(byte: u8) -> Option<i32> {
    match byte {
        b'A'..=b'Z' => Some(i32::from(byte - b'A')),
        b'a'..=b'z' => Some(i32::from(byte - b'a') + 26),
        b'0'..=b'9' => Some(i32::from(byte - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}
