//! Minimal x86-64 instruction encoder.
//!
//! Rustz emits machine code directly: there is no external assembler or
//! compiler backend in the pipeline. This module covers exactly the
//! instruction forms the code generator needs, encoded by hand with explicit
//! REX/ModRM bytes. Labels and 32-bit relative fixups are resolved by
//! [`Assembler::finish`] so forward references (calls, jumps, string data)
//! work naturally.

use alloc::vec::Vec;

/// General-purpose 64-bit registers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reg {
    Rax,
    Rcx,
    Rdx,
    Rsp,
    Rbp,
    Rsi,
    Rdi,
    R8,
    R9,
    R10,
    R11,
}

impl Reg {
    const fn code(self) -> u8 {
        match self {
            Reg::Rax => 0,
            Reg::Rcx => 1,
            Reg::Rdx => 2,
            Reg::Rsp => 4,
            Reg::Rbp => 5,
            Reg::Rsi => 6,
            Reg::Rdi => 7,
            Reg::R8 => 8,
            Reg::R9 => 9,
            Reg::R10 => 10,
            Reg::R11 => 11,
        }
    }
}

/// Condition codes shared by `setcc` and `jcc`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cond {
    Eq = 0x4,
    Ne = 0x5,
    /// Unsigned `<`
    Below = 0x2,
    /// Unsigned `<=`
    BelowEq = 0x6,
    /// Unsigned `>`
    Above = 0x7,
    /// Unsigned `>=`
    AboveEq = 0x3,
    Lt = 0xc,
    Ge = 0xd,
    Le = 0xe,
    Gt = 0xf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Label(usize);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AssemblyError {
    /// A fixup referenced a label that was never defined.
    UndefinedLabel(usize),
    /// A branch target is out of reach of a 32-bit relative displacement.
    RelativeOutOfRange,
}

struct Fixup {
    label: Label,
    /// Offset of the 32-bit relative displacement field.
    at: usize,
    /// Byte offset added to the label address (e.g. second word of a slot).
    addend: i64,
}

/// A byte buffer with labels and rel32 fixups.
pub struct Assembler {
    bytes: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<Fixup>,
}

impl Assembler {
    pub fn new() -> Self {
        Self {
            bytes: Vec::new(),
            labels: Vec::new(),
            fixups: Vec::new(),
        }
    }

    pub fn new_label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len() - 1)
    }

    pub fn define(&mut self, label: Label) {
        self.labels[label.0] = Some(self.bytes.len());
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Offset of a defined label.
    pub fn offset_of(&self, label: Label) -> u64 {
        self.labels[label.0].expect("label is defined") as u64
    }

    /// Resolves every fixup against the defined labels.
    pub fn finish(&mut self) -> Result<(), AssemblyError> {
        for fixup in &self.fixups {
            let target =
                self.labels[fixup.label.0].ok_or(AssemblyError::UndefinedLabel(fixup.label.0))?;
            let next_instruction = fixup.at + 4;
            let relative = target as i64 + fixup.addend - next_instruction as i64;
            let relative =
                i32::try_from(relative).map_err(|_| AssemblyError::RelativeOutOfRange)?;
            self.bytes[fixup.at..fixup.at + 4].copy_from_slice(&relative.to_le_bytes());
        }
        Ok(())
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// Overwrites a previously emitted 32-bit little-endian field.
    pub fn patch_u32(&mut self, at: usize, value: u32) {
        self.bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    // -- raw output -------------------------------------------------------

    pub fn byte(&mut self, byte: u8) {
        self.bytes.push(byte);
    }

    fn u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn rex(&mut self, wide: bool, reg: u8, rm: u8) {
        let rex = 0x40 | (u8::from(wide) << 3) | ((reg >> 3) & 1) << 2 | ((rm >> 3) & 1);
        if rex != 0x40 {
            self.byte(rex);
        }
    }

    fn modrm_reg(reg: u8, rm: u8) -> u8 {
        0xc0 | ((reg & 7) << 3) | (rm & 7)
    }

    fn modrm_rbp_disp32(reg: u8) -> u8 {
        0x85 | ((reg & 7) << 3)
    }

    fn modrm_rip(reg: u8) -> u8 {
        0x05 | ((reg & 7) << 3)
    }

    fn modrm_disp32(reg: u8, rm: u8) -> u8 {
        0x80 | ((reg & 7) << 3) | (rm & 7)
    }

    fn rel32(&mut self, label: Label) {
        self.rel32_with_addend(label, 0);
    }

    fn rel32_with_addend(&mut self, label: Label, addend: i64) {
        self.fixups.push(Fixup {
            label,
            at: self.bytes.len(),
            addend,
        });
        self.u32(0);
    }

    /// Appends a raw 64-bit little-endian value (used for static data).
    pub fn raw_u64(&mut self, value: u64) {
        self.u64(value);
    }

    /// Pads with zero bytes until the length is a multiple of `alignment`.
    pub fn align_to(&mut self, alignment: usize) {
        while !self.bytes.len().is_multiple_of(alignment) {
            self.bytes.push(0);
        }
    }

    // -- instructions -----------------------------------------------------

    pub fn push(&mut self, register: Reg) {
        self.rex(false, 0, register.code());
        self.byte(0x50 + (register.code() & 7));
    }

    pub fn pop(&mut self, register: Reg) {
        self.rex(false, 0, register.code());
        self.byte(0x58 + (register.code() & 7));
    }

    /// `mov dst, src`
    pub fn mov_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(true, src.code(), dst.code());
        self.byte(0x89);
        self.byte(Self::modrm_reg(src.code(), dst.code()));
    }

    /// `mov reg, imm` (sign-extended imm32 when it fits, imm64 otherwise).
    pub fn mov_ri(&mut self, register: Reg, value: i64) {
        match i32::try_from(value) {
            Ok(short) => {
                self.rex(true, 0, register.code());
                self.byte(0xc7);
                self.byte(Self::modrm_reg(0, register.code()));
                self.u32(short as u32);
            }
            Err(_) => {
                self.rex(true, 0, register.code());
                self.byte(0xb8 + (register.code() & 7));
                self.u64(value as u64);
            }
        }
    }

    /// `mov reg32, imm32` (zero-extends into the full register).
    pub fn mov_r32_imm32(&mut self, register: Reg, value: u32) {
        self.rex(false, 0, register.code());
        self.byte(0xb8 + (register.code() & 7));
        self.u32(value);
    }

    /// `mov dst, [rbp + disp32]`
    pub fn mov_rbp_load(&mut self, dst: Reg, disp: i32) {
        self.rex(true, dst.code(), Reg::Rbp.code());
        self.byte(0x8b);
        self.byte(Self::modrm_rbp_disp32(dst.code()));
        self.u32(disp as u32);
    }

    /// `mov [rbp + disp32], src`
    pub fn mov_rbp_store(&mut self, src: Reg, disp: i32) {
        self.rex(true, src.code(), Reg::Rbp.code());
        self.byte(0x89);
        self.byte(Self::modrm_rbp_disp32(src.code()));
        self.u32(disp as u32);
    }

    /// `lea dst, [rip + disp32]` with the displacement fixed up to `label`.
    pub fn lea_rip(&mut self, dst: Reg, label: Label) {
        self.lea_rip_addend(dst, label, 0);
    }

    /// `lea dst, [rip + disp32]` with the displacement fixed up to
    /// `label + addend`.
    pub fn lea_rip_addend(&mut self, dst: Reg, label: Label, addend: i64) {
        self.rex(true, dst.code(), 0);
        self.byte(0x8d);
        self.byte(Self::modrm_rip(dst.code()));
        self.rel32_with_addend(label, addend);
    }

    /// `mov dst, [rip + disp32]` with the displacement fixed up to
    /// `label + addend`.
    pub fn mov_rip_load(&mut self, dst: Reg, label: Label, addend: i64) {
        self.rex(true, dst.code(), 0);
        self.byte(0x8b);
        self.byte(Self::modrm_rip(dst.code()));
        self.rel32_with_addend(label, addend);
    }

    /// `mov [rip + disp32], src` with the displacement fixed up to
    /// `label + addend`.
    pub fn mov_rip_store(&mut self, src: Reg, label: Label, addend: i64) {
        self.rex(true, src.code(), 0);
        self.byte(0x89);
        self.byte(Self::modrm_rip(src.code()));
        self.rel32_with_addend(label, addend);
    }

    /// `lea dst, [rbp + disp32]`.
    pub fn lea_rbp(&mut self, dst: Reg, disp: i32) {
        self.rex(true, dst.code(), Reg::Rbp.code());
        self.byte(0x8d);
        self.byte(Self::modrm_rbp_disp32(dst.code()));
        self.u32(disp as u32);
    }

    /// `mov dst, [base + disp32]`. `base` must not be `RSP` (no SIB form).
    pub fn mov_mem_reg_load(&mut self, dst: Reg, base: Reg, disp: i32) {
        debug_assert_ne!(base, Reg::Rsp);
        self.rex(true, dst.code(), base.code());
        self.byte(0x8b);
        self.byte(Self::modrm_disp32(dst.code(), base.code()));
        self.u32(disp as u32);
    }

    /// `mov [base + disp32], src`. `base` must not be `RSP` (no SIB form).
    pub fn mov_mem_reg_store(&mut self, src: Reg, base: Reg, disp: i32) {
        debug_assert_ne!(base, Reg::Rsp);
        self.rex(true, src.code(), base.code());
        self.byte(0x89);
        self.byte(Self::modrm_disp32(src.code(), base.code()));
        self.u32(disp as u32);
    }

    fn alu_rr(&mut self, opcode: u8, dst: Reg, src: Reg) {
        self.rex(true, src.code(), dst.code());
        self.byte(opcode);
        self.byte(Self::modrm_reg(src.code(), dst.code()));
    }

    /// `add dst, src`
    pub fn add_rr(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(0x01, dst, src);
    }

    /// `sub dst, src`
    pub fn sub_rr(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(0x29, dst, src);
    }

    /// `and dst, src`
    pub fn and_rr(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(0x21, dst, src);
    }

    /// `or dst, src`
    pub fn or_rr(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(0x09, dst, src);
    }

    /// `xor dst, src`
    pub fn xor_rr(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(0x31, dst, src);
    }

    /// `cmp lhs, rhs` (sets flags for `lhs - rhs`).
    pub fn cmp_rr(&mut self, lhs: Reg, rhs: Reg) {
        self.alu_rr(0x39, lhs, rhs);
    }

    /// `test lhs, rhs` (sets flags for `lhs & rhs`).
    pub fn test_rr(&mut self, lhs: Reg, rhs: Reg) {
        self.alu_rr(0x85, lhs, rhs);
    }

    /// `imul dst, src`
    pub fn imul_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(true, dst.code(), src.code());
        self.byte(0x0f);
        self.byte(0xaf);
        self.byte(Self::modrm_reg(dst.code(), src.code()));
    }

    /// `neg register`
    pub fn neg(&mut self, register: Reg) {
        self.rex(true, 0, register.code());
        self.byte(0xf7);
        self.byte(Self::modrm_reg(3, register.code()));
    }

    /// `not register` (bitwise complement)
    pub fn not(&mut self, register: Reg) {
        self.rex(true, 0, register.code());
        self.byte(0xf7);
        self.byte(Self::modrm_reg(2, register.code()));
    }

    /// `idiv register` (signed divide `rdx:rax` by `register`).
    pub fn idiv(&mut self, register: Reg) {
        self.rex(true, 0, register.code());
        self.byte(0xf7);
        self.byte(Self::modrm_reg(7, register.code()));
    }

    /// `div register` (unsigned divide `rdx:rax` by `register`).
    pub fn div(&mut self, register: Reg) {
        self.rex(true, 0, register.code());
        self.byte(0xf7);
        self.byte(Self::modrm_reg(6, register.code()));
    }

    /// `cqo` (sign-extend `rax` into `rdx`).
    pub fn cqo(&mut self) {
        self.byte(0x48);
        self.byte(0x99);
    }

    fn shift_cl(&mut self, extension: u8, register: Reg) {
        self.rex(true, 0, register.code());
        self.byte(0xd3);
        self.byte(Self::modrm_reg(extension, register.code()));
    }

    /// `shl register, cl`
    pub fn shl_cl(&mut self, register: Reg) {
        self.shift_cl(4, register);
    }

    /// `shr register, cl` (logical)
    pub fn shr_cl(&mut self, register: Reg) {
        self.shift_cl(5, register);
    }

    /// `sar register, cl` (arithmetic)
    pub fn sar_cl(&mut self, register: Reg) {
        self.shift_cl(7, register);
    }

    fn shift_imm8(&mut self, extension: u8, register: Reg, count: u8) {
        self.rex(true, 0, register.code());
        self.byte(0xc1);
        self.byte(Self::modrm_reg(extension, register.code()));
        self.byte(count);
    }

    /// `shl register, imm8`
    pub fn shl_ri(&mut self, register: Reg, count: u8) {
        self.shift_imm8(4, register, count);
    }

    /// `sar register, imm8`
    pub fn sar_ri(&mut self, register: Reg, count: u8) {
        self.shift_imm8(7, register, count);
    }

    /// `imul dst, src, imm32`
    pub fn imul_rri(&mut self, dst: Reg, src: Reg, immediate: i32) {
        self.rex(true, dst.code(), src.code());
        self.byte(0x69);
        self.byte(Self::modrm_reg(dst.code(), src.code()));
        self.u32(immediate as u32);
    }

    /// `add register, imm32`
    pub fn add_ri(&mut self, register: Reg, immediate: i32) {
        self.rex(true, 0, register.code());
        self.byte(0x81);
        self.byte(Self::modrm_reg(0, register.code()));
        self.u32(immediate as u32);
    }

    /// `and r64, imm32` (the immediate is sign-extended by the CPU; callers
    /// pass masks that fit in a positive 32-bit value).
    pub fn and_ri(&mut self, register: Reg, value: u32) {
        self.rex(true, 0, register.code());
        self.byte(0x81);
        self.byte(Self::modrm_reg(4, register.code()));
        self.u32(value);
    }

    /// `and r32, imm32` (zeroes the upper 32 bits of the register).
    pub fn and_r32_imm32(&mut self, register: Reg, value: u32) {
        self.rex(false, 0, register.code());
        self.byte(0x81);
        self.byte(Self::modrm_reg(4, register.code()));
        self.u32(value);
    }

    /// `mov eax, eax` (zero-extends the low 32 bits of `RAX`).
    pub fn zero_extend_eax(&mut self) {
        self.byte(0x89);
        self.byte(0xc0);
    }

    /// `setCC al` — writes only `AL`; the upper bits of `EAX`/`RAX` are
    /// unchanged. Callers must emit [`Self::movzx_eax_al`] (or equivalent)
    /// before reading the result as a full register value.
    pub fn setcc(&mut self, condition: Cond) {
        self.byte(0x0f);
        self.byte(0x90 + condition as u8);
        self.byte(0xc0);
    }

    /// `movzx eax, al`
    pub fn movzx_eax_al(&mut self) {
        self.byte(0x0f);
        self.byte(0xb6);
        self.byte(0xc0);
    }

    /// `jmp label`
    pub fn jmp(&mut self, label: Label) {
        self.byte(0xe9);
        self.rel32(label);
    }

    /// `jCC label`
    pub fn jcc(&mut self, condition: Cond, label: Label) {
        self.byte(0x0f);
        self.byte(0x80 + condition as u8);
        self.rel32(label);
    }

    /// `call label`
    pub fn call(&mut self, label: Label) {
        self.byte(0xe8);
        self.rel32(label);
    }

    /// `call reg` (indirect call through a register).
    pub fn call_reg(&mut self, register: Reg) {
        self.rex(false, 0, register.code());
        self.byte(0xff);
        self.byte(0xd0 | (register.code() & 7));
    }

    /// `ret`
    pub fn ret(&mut self) {
        self.byte(0xc3);
    }

    /// `leave` (`mov rsp, rbp; pop rbp`).
    pub fn leave(&mut self) {
        self.byte(0xc9);
    }

    /// `ud2`: the architecturally defined invalid-opcode trap.
    pub fn ud2(&mut self) {
        self.byte(0x0f);
        self.byte(0x0b);
    }

    /// `int imm8`, used for Rustix's `int 0x80` syscall gate.
    pub fn interrupt(&mut self, vector: u8) {
        self.byte(0xcd);
        self.byte(vector);
    }

    /// `and rsp, imm8` (sign-extended); `and rsp, -16` aligns the stack.
    pub fn and_rsp_imm8(&mut self, value: i8) {
        self.byte(0x48);
        self.byte(0x83);
        self.byte(Self::modrm_reg(4, Reg::Rsp.code()));
        self.byte(value as u8);
    }

    /// `sub rsp, imm32`; returns the offset of the immediate for patching.
    pub fn sub_rsp_imm32(&mut self, value: u32) -> usize {
        self.byte(0x48);
        self.byte(0x81);
        self.byte(Self::modrm_reg(5, Reg::Rsp.code()));
        let at = self.bytes.len();
        self.u32(value);
        at
    }

    /// `xor reg32, reg32`: zeroes the full 64-bit register.
    pub fn zero_reg(&mut self, register: Reg) {
        self.rex(false, register.code(), register.code());
        self.byte(0x31);
        self.byte(Self::modrm_reg(register.code(), register.code()));
    }
}

impl Default for Assembler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn assembled(emit: impl FnOnce(&mut Assembler)) -> Vec<u8> {
        let mut assembler = Assembler::new();
        emit(&mut assembler);
        assembler.finish().expect("labels resolve");
        assembler.into_bytes()
    }

    #[test]
    fn encodes_register_moves_and_stack_ops() {
        assert_eq!(assembled(|a| a.push(Reg::Rbp)), vec![0x55]);
        assert_eq!(assembled(|a| a.push(Reg::R9)), vec![0x41, 0x51]);
        assert_eq!(assembled(|a| a.push(Reg::R10)), vec![0x41, 0x52]);
        assert_eq!(assembled(|a| a.pop(Reg::Rdi)), vec![0x5f]);
        assert_eq!(
            assembled(|a| a.mov_rr(Reg::Rbp, Reg::Rsp)),
            vec![0x48, 0x89, 0xe5]
        );
        assert_eq!(
            assembled(|a| a.mov_rr(Reg::Rdi, Reg::Rax)),
            vec![0x48, 0x89, 0xc7]
        );
    }

    #[test]
    fn encodes_immediate_moves() {
        assert_eq!(
            assembled(|a| a.mov_ri(Reg::Rax, 1)),
            vec![0x48, 0xc7, 0xc0, 0x01, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            assembled(|a| a.mov_ri(Reg::Rax, 0x1_0000_0000)),
            vec![0x48, 0xb8, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            assembled(|a| a.mov_ri(Reg::Rax, -1)),
            vec![0x48, 0xc7, 0xc0, 0xff, 0xff, 0xff, 0xff]
        );
        assert_eq!(
            assembled(|a| a.mov_r32_imm32(Reg::Rdx, 5)),
            vec![0xba, 0x05, 0x00, 0x00, 0x00]
        );
    }

    #[test]
    fn encodes_rbp_relative_memory_ops() {
        // Always the disp32 form: mod = 10, rm = 101 (rbp), reg = destination.
        assert_eq!(
            assembled(|a| a.mov_rbp_load(Reg::Rax, -8)),
            vec![0x48, 0x8b, 0x85, 0xf8, 0xff, 0xff, 0xff]
        );
        assert_eq!(
            assembled(|a| a.mov_rbp_store(Reg::Rdi, -8)),
            vec![0x48, 0x89, 0xbd, 0xf8, 0xff, 0xff, 0xff]
        );
    }

    #[test]
    fn encodes_alu_ops() {
        assert_eq!(
            assembled(|a| a.add_rr(Reg::Rax, Reg::Rcx)),
            vec![0x48, 0x01, 0xc8]
        );
        assert_eq!(
            assembled(|a| a.sub_rr(Reg::Rax, Reg::Rcx)),
            vec![0x48, 0x29, 0xc8]
        );
        assert_eq!(
            assembled(|a| a.cmp_rr(Reg::Rax, Reg::Rcx)),
            vec![0x48, 0x39, 0xc8]
        );
        assert_eq!(
            assembled(|a| a.test_rr(Reg::Rax, Reg::Rax)),
            vec![0x48, 0x85, 0xc0]
        );
        assert_eq!(
            assembled(|a| a.imul_rr(Reg::Rax, Reg::Rcx)),
            vec![0x48, 0x0f, 0xaf, 0xc1]
        );
        assert_eq!(assembled(|a| a.neg(Reg::Rax)), vec![0x48, 0xf7, 0xd8]);
        assert_eq!(assembled(|a| a.idiv(Reg::Rcx)), vec![0x48, 0xf7, 0xf9]);
        assert_eq!(assembled(|a| a.cqo()), vec![0x48, 0x99]);
    }

    #[test]
    fn encodes_shifts_and_sets() {
        assert_eq!(assembled(|a| a.shl_cl(Reg::Rax)), vec![0x48, 0xd3, 0xe0]);
        assert_eq!(assembled(|a| a.sar_cl(Reg::Rax)), vec![0x48, 0xd3, 0xf8]);
        assert_eq!(assembled(|a| a.setcc(Cond::Eq)), vec![0x0f, 0x94, 0xc0]);
        assert_eq!(assembled(|a| a.movzx_eax_al()), vec![0x0f, 0xb6, 0xc0]);
    }

    #[test]
    fn encodes_misc_ops() {
        assert_eq!(assembled(|a| a.ret()), vec![0xc3]);
        assert_eq!(assembled(|a| a.leave()), vec![0xc9]);
        assert_eq!(assembled(|a| a.ud2()), vec![0x0f, 0x0b]);
        assert_eq!(assembled(|a| a.interrupt(0x80)), vec![0xcd, 0x80]);
        assert_eq!(
            assembled(|a| a.and_rsp_imm8(-16)),
            vec![0x48, 0x83, 0xe4, 0xf0]
        );
        assert_eq!(
            assembled(|a| {
                a.sub_rsp_imm32(0);
            }),
            vec![0x48, 0x81, 0xec, 0x00, 0x00, 0x00, 0x00]
        );
        assert_eq!(assembled(|a| a.zero_reg(Reg::Rdi)), vec![0x31, 0xff]);
    }

    #[test]
    fn resolves_backward_and_forward_branches() {
        // Forward jump over nothing: target == next instruction.
        assert_eq!(
            assembled(|a| {
                let label = a.new_label();
                a.jmp(label);
                a.define(label);
            }),
            vec![0xe9, 0x00, 0x00, 0x00, 0x00]
        );
        // Backward jump to offset 0: 0 - 5 = -5.
        assert_eq!(
            assembled(|a| {
                let label = a.new_label();
                a.define(label);
                a.jmp(label);
            }),
            vec![0xe9, 0xfb, 0xff, 0xff, 0xff]
        );
        assert_eq!(
            assembled(|a| {
                let label = a.new_label();
                a.jcc(Cond::Eq, label);
                a.define(label);
            }),
            vec![0x0f, 0x84, 0x00, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            assembled(|a| {
                let label = a.new_label();
                a.call(label);
                a.define(label);
            }),
            vec![0xe8, 0x00, 0x00, 0x00, 0x00]
        );
    }

    #[test]
    fn resolves_rip_relative_lea() {
        assert_eq!(
            assembled(|a| {
                let label = a.new_label();
                a.lea_rip(Reg::Rax, label);
                a.define(label);
            }),
            vec![0x48, 0x8d, 0x05, 0x00, 0x00, 0x00, 0x00]
        );
    }

    #[test]
    fn rejects_undefined_label() {
        let mut assembler = Assembler::new();
        let label = assembler.new_label();
        assembler.jmp(label);
        assert_eq!(assembler.finish(), Err(AssemblyError::UndefinedLabel(0)));
    }

    #[test]
    fn patches_immediate() {
        let mut assembler = Assembler::new();
        let at = assembler.sub_rsp_imm32(0);
        assembler.patch_u32(at, 0x40);
        assembler.finish().unwrap();
        assert_eq!(
            assembler.into_bytes(),
            vec![0x48, 0x81, 0xec, 0x40, 0x00, 0x00, 0x00]
        );
    }

    #[test]
    fn encodes_rip_relative_moves_with_addends() {
        assert_eq!(
            assembled(|a| {
                let label = a.new_label();
                a.mov_rip_load(Reg::Rax, label, 0);
                a.mov_rip_load(Reg::Rdx, label, 8);
                a.mov_rip_store(Reg::Rax, label, 0);
                a.define(label);
            }),
            vec![
                0x48, 0x8b, 0x05, 0x0e, 0x00, 0x00, 0x00, // mov rax, [rip+14]
                0x48, 0x8b, 0x15, 0x0f, 0x00, 0x00, 0x00, // mov rdx, [rip+15]
                0x48, 0x89, 0x05, 0x00, 0x00, 0x00, 0x00, // mov [rip+0], rax
            ]
        );
    }

    #[test]
    fn encodes_bitwise_and_div_ops() {
        assert_eq!(assembled(|a| a.not(Reg::Rax)), vec![0x48, 0xf7, 0xd0]);
        assert_eq!(assembled(|a| a.div(Reg::Rcx)), vec![0x48, 0xf7, 0xf1]);
        assert_eq!(assembled(|a| a.shr_cl(Reg::Rax)), vec![0x48, 0xd3, 0xe8]);
        assert_eq!(
            assembled(|a| a.shl_ri(Reg::Rax, 34)),
            vec![0x48, 0xc1, 0xe0, 34]
        );
        assert_eq!(
            assembled(|a| a.sar_ri(Reg::Rax, 34)),
            vec![0x48, 0xc1, 0xf8, 34]
        );
        assert_eq!(
            assembled(|a| a.and_ri(Reg::Rax, 0xff)),
            vec![0x48, 0x81, 0xe0, 0xff, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            assembled(|a| a.and_r32_imm32(Reg::Rcx, 31)),
            vec![0x81, 0xe1, 31, 0x00, 0x00, 0x00]
        );
        assert_eq!(assembled(|a| a.zero_extend_eax()), vec![0x89, 0xc0]);
    }

    #[test]
    fn encodes_unsigned_conditions() {
        assert_eq!(assembled(|a| a.setcc(Cond::Below)), vec![0x0f, 0x92, 0xc0]);
        assert_eq!(
            assembled(|a| a.setcc(Cond::BelowEq)),
            vec![0x0f, 0x96, 0xc0]
        );
        assert_eq!(assembled(|a| a.setcc(Cond::Above)), vec![0x0f, 0x97, 0xc0]);
        assert_eq!(
            assembled(|a| a.setcc(Cond::AboveEq)),
            vec![0x0f, 0x93, 0xc0]
        );
    }

    #[test]
    fn emits_raw_data_and_alignment() {
        let mut assembler = Assembler::new();
        assembler.byte(1);
        assembler.align_to(8);
        assembler.raw_u64(0x0102_0304_0506_0708);
        assembler.finish().unwrap();
        assert_eq!(
            assembler.into_bytes(),
            vec![1, 0, 0, 0, 0, 0, 0, 0, 8, 7, 6, 5, 4, 3, 2, 1]
        );
    }
}
