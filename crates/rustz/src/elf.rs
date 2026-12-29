//! Static ELF64 executable writer for Rustix user images.
//!
//! The Rustix loader accepts a static, non-interpreted ELF64 executable
//! (`ET_EXEC`, `EM_X86_64`) whose `PT_LOAD` segments are page-aligned,
//! readable, never writable and executable at the same time, non-overlapping,
//! and contain the entry point in a readable executable segment. The Rustix
//! SDK linker script links applications at `0x40000000` with `_start` as the
//! entry. This writer produces the same shape directly from compiler output:
//!
//! ```text
//! file offset 0x0000: ELF header + program headers (not mapped)
//! file offset 0x1000: text segment  (R+X) at USER_BASE
//! file offset .....: data segment  (R+W) at USER_BASE + aligned text size
//! ```
//!
//! There are no section headers, no interpreter, no dynamic segment, and no
//! TLS segment, matching what the kernel's ELF validator accepts.

use alloc::vec::Vec;

/// Base virtual address of a Rustix user image (matches the SDK linker script).
pub const USER_BASE: u64 = 0x4000_0000;
pub const PAGE_SIZE: u64 = 4096;

const ELF_HEADER_SIZE: usize = 64;
const PROGRAM_HEADER_SIZE: usize = 56;

const ET_EXEC: u16 = 2;
const EM_X86_64: u16 = 62;
const PT_LOAD: u32 = 1;
const PF_EXECUTE: u32 = 1;
const PF_WRITE: u32 = 2;
const PF_READ: u32 = 4;

fn align_up(value: u64, alignment: u64) -> u64 {
    (value + alignment - 1) & !(alignment - 1)
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// Writes a text-only executable.
pub fn write_executable(entry_offset: u64, text: &[u8]) -> Result<Vec<u8>, &'static str> {
    write_executable_with_data(entry_offset, text, &[])
}

/// Checks the loader contract invariants the writer relies on.
fn validate(entry_offset: u64, text: &[u8]) -> Result<(), &'static str> {
    if text.is_empty() {
        return Err("an executable needs a text segment");
    }
    if entry_offset >= text.len() as u64 {
        return Err("the entry point must lie inside the text segment");
    }
    Ok(())
}

/// Writes an executable with an optional read/write data segment.
pub fn write_executable_with_data(
    entry_offset: u64,
    text: &[u8],
    data: &[u8],
) -> Result<Vec<u8>, &'static str> {
    validate(entry_offset, text)?;

    let text_file_offset = PAGE_SIZE;
    let text_size = align_up(text.len() as u64, PAGE_SIZE);
    let data_file_offset = text_file_offset + text_size;
    let data_virtual = USER_BASE + text_size;
    let entry = USER_BASE + entry_offset;
    let program_headers: u16 = if data.is_empty() { 1 } else { 2 };

    let mut image = Vec::new();
    image.extend_from_slice(&[0x7f, b'E', b'L', b'F']);
    image.push(2); // ELFCLASS64
    image.push(1); // ELFDATA2LSB
    image.push(1); // EV_CURRENT
    image.push(0); // ELFOSABI_NONE
    image.resize(16, 0);
    push_u16(&mut image, ET_EXEC);
    push_u16(&mut image, EM_X86_64);
    push_u32(&mut image, 1); // e_version
    push_u64(&mut image, entry);
    push_u64(&mut image, ELF_HEADER_SIZE as u64); // e_phoff
    push_u64(&mut image, 0); // e_shoff
    push_u32(&mut image, 0); // e_flags
    push_u16(&mut image, ELF_HEADER_SIZE as u16); // e_ehsize
    push_u16(&mut image, PROGRAM_HEADER_SIZE as u16); // e_phentsize
    push_u16(&mut image, program_headers); // e_phnum
    push_u16(&mut image, 0); // e_shentsize
    push_u16(&mut image, 0); // e_shnum
    push_u16(&mut image, 0); // e_shstrndx

    // Text segment: read + execute.
    push_u32(&mut image, PT_LOAD);
    push_u32(&mut image, PF_READ | PF_EXECUTE);
    push_u64(&mut image, text_file_offset);
    push_u64(&mut image, USER_BASE);
    push_u64(&mut image, USER_BASE);
    push_u64(&mut image, text.len() as u64);
    push_u64(&mut image, text.len() as u64);
    push_u64(&mut image, PAGE_SIZE);

    if !data.is_empty() {
        // Data segment: read + write.
        push_u32(&mut image, PT_LOAD);
        push_u32(&mut image, PF_READ | PF_WRITE);
        push_u64(&mut image, data_file_offset);
        push_u64(&mut image, data_virtual);
        push_u64(&mut image, data_virtual);
        push_u64(&mut image, data.len() as u64);
        push_u64(&mut image, data.len() as u64);
        push_u64(&mut image, PAGE_SIZE);
    }

    image.resize(text_file_offset as usize, 0);
    image.extend_from_slice(text);
    if !data.is_empty() {
        image.resize(data_file_offset as usize, 0);
        image.extend_from_slice(data);
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_u16(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
    }

    fn read_u32(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    fn read_u64(bytes: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
    }

    #[test]
    fn writes_loader_compatible_header() {
        let text = [0x90u8; 32];
        let image = write_executable(16, &text).expect("valid image");
        assert_eq!(&image[0..4], b"\x7fELF");
        assert_eq!(image[4], 2); // ELFCLASS64
        assert_eq!(image[5], 1); // little endian
        assert_eq!(read_u16(&image, 16), ET_EXEC);
        assert_eq!(read_u16(&image, 18), EM_X86_64);
        assert_eq!(read_u64(&image, 24), USER_BASE + 16);
        assert_eq!(read_u64(&image, 32), 64); // e_phoff
        assert_eq!(read_u16(&image, 52), 64);
        assert_eq!(read_u16(&image, 54), 56);
        assert_eq!(read_u16(&image, 56), 1); // one PT_LOAD
    }

    #[test]
    fn text_segment_is_page_aligned_readable_and_executable() {
        let text = [0x90u8; 33];
        let image = write_executable(0, &text).expect("valid image");
        let phdr = 64;
        assert_eq!(read_u32(&image, phdr), PT_LOAD);
        assert_eq!(read_u32(&image, phdr + 4), PF_READ | PF_EXECUTE);
        let offset = read_u64(&image, phdr + 8);
        let vaddr = read_u64(&image, phdr + 16);
        let filesz = read_u64(&image, phdr + 32);
        let align = read_u64(&image, phdr + 48);
        assert_eq!(offset, PAGE_SIZE);
        assert_eq!(vaddr, USER_BASE);
        assert_eq!(filesz, 33);
        assert_eq!(align, PAGE_SIZE);
        assert_eq!(offset % align, vaddr % align);
        assert_eq!(&image[offset as usize..offset as usize + 33], &text[..]);
    }

    #[test]
    fn data_segment_follows_aligned_text_and_is_not_executable() {
        let text = [0x90u8; 4097];
        let data = [1u8, 2, 3, 4];
        let image = write_executable_with_data(0, &text, &data).expect("valid image");
        let phdr = 64;
        assert_eq!(read_u16(&image, 56), 2);
        let second = phdr + 56;
        assert_eq!(read_u32(&image, second), PT_LOAD);
        assert_eq!(read_u32(&image, second + 4), PF_READ | PF_WRITE);
        let offset = read_u64(&image, second + 8);
        let vaddr = read_u64(&image, second + 16);
        let filesz = read_u64(&image, second + 32);
        assert_eq!(offset, PAGE_SIZE + 2 * PAGE_SIZE);
        assert_eq!(vaddr, USER_BASE + 2 * PAGE_SIZE);
        assert_eq!(filesz, 4);
        assert_eq!(&image[offset as usize..offset as usize + 4], &data);
    }

    #[test]
    fn rejects_entry_outside_text() {
        assert!(validate(64, &[0x90u8; 16]).is_err());
        assert!(validate(0, &[]).is_err());
        assert!(validate(15, &[0x90u8; 16]).is_ok());
    }
}
