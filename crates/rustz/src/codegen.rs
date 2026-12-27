//! x86-64 code generation for checked rustz programs.
//!
//! The generator is a simple stack machine over the syntax tree: every
//! expression leaves its result in `RAX` (word 0) and, for two-word values
//! such as `str`, `RDX` (word 1). Intermediate values and call arguments are
//! spilled on the machine stack, so nested calls cannot clobber live values.
//!
//! Calling convention (rustz-internal):
//! - argument words in `RDI`, `RSI`, `RDX`, `RCX`, `R8`, `R9` (in order),
//! - return words in `RAX` then `RDX`,
//! - `RBP`-based frames, 16-byte stack alignment at calls,
//! - all registers except `RBP`/`RSP` are caller-saved.
//!
//! The Rustix syscall gate is `int 0x80` with the number in `RAX` and
//! arguments in `RDI`, `RSI`, `RDX`, `R10`, `R8`, `R9`.
//!
//! Layout of the emitted text segment: all function code, then the entry
//! stub, then string literals and immutable statics (aligned to 8 bytes). If
//! there are any `static mut` items, the remainder is zero-padded to a page
//! boundary and followed by the writable data segment; the assembler resolves
//! RIP-relative references across both because its offsets match the virtual
//! address layout (`USER_BASE + offset`). The ELF writer splits the buffer at
//! the recorded page boundary into the R+X text and R+W data `PT_LOAD`s.
//!
//! `generate` must only be called with a program accepted by
//! [`crate::check::analyze`]; it trusts the checker for name resolution and
//! types. Code emitted after a diverging expression may never execute, so it
//! is allowed to be unreachable but must stay stack-balanced.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::asm::{Assembler, Cond, Label, Reg};
use crate::ast::{
    qualified_name, BinOp, Block, Expr, ExprKind, FnDef, MatchArm, MatchBody, Pattern, Program,
    Stmt, UnaryOp,
};
use crate::check::Analysis;
use crate::diag::Diagnostic;
use crate::elf::{self, PAGE_SIZE, USER_BASE};
use crate::format::{parse_format_string, FormatSegment, FormatSpec};
use crate::types::{
    builtin_signature, ConstValue, EnumLayout, FnSig, IntType, ItemInfo, ItemKind, StructLayout, Ty,
};

/// Registers that carry argument words, in order.
const ARGUMENT_REGISTERS: [Reg; 6] = [Reg::Rdi, Reg::Rsi, Reg::Rdx, Reg::Rcx, Reg::R8, Reg::R9];

/// Registers that carry expression result / return words, in order. Matches
/// [`crate::types::MAX_RETURN_WORDS`].
const RETURN_REGISTERS: [Reg; 6] = [Reg::Rax, Reg::Rdx, Reg::Rcx, Reg::Rsi, Reg::R8, Reg::R9];

/// Compiles a validated program into a static Rustix ELF executable.
pub fn generate(program: &Program, analysis: &Analysis) -> Result<Vec<u8>, Diagnostic> {
    let mut generator = Generator {
        asm: Assembler::new(),
        signatures: &analysis.signatures,
        items: &analysis.items,
        item_order: &analysis.item_order,
        structs: &analysis.structs,
        enums: &analysis.enums,
        type_table: &analysis.type_table,
        dyn_vtables: &analysis.dyn_vtables,
        vtable_labels: BTreeMap::new(),
        strings: Vec::new(),
        function_labels: BTreeMap::new(),
        item_labels: BTreeMap::new(),
        data_start: None,
    };
    for key in analysis.dyn_vtables.keys() {
        let label = generator.asm.new_label();
        generator.vtable_labels.insert(*key, label);
    }
    for function in &program.functions {
        let label = generator.asm.new_label();
        generator
            .function_labels
            .insert(qualified_name(&function.module, &function.name), label);
    }
    for name in analysis.item_order.iter() {
        let label = generator.asm.new_label();
        generator.item_labels.insert(name.clone(), label);
    }
    let entry = generator.asm.new_label();
    for function in &program.functions {
        generator.emit_function(function);
    }
    generator.emit_entry_stub(entry, analysis.main_ret);
    generator.emit_static_data();
    generator
        .asm
        .finish()
        .expect("every emitted label is defined");
    let entry_offset = generator.asm.offset_of(entry);
    let data_start = generator.data_start;
    let bytes = generator.asm.into_bytes();
    let elf_error = |message: &'static str| Diagnostic::without_span(message);
    match data_start {
        Some(data_start) => elf::write_executable_with_data(
            entry_offset,
            &bytes[..data_start],
            &bytes[data_start..],
        )
        .map_err(elf_error),
        None => elf::write_executable(entry_offset, &bytes).map_err(elf_error),
    }
}

/// One word inside a local variable slot.
#[derive(Clone, Copy, Debug)]
struct Local {
    /// Distance from `RBP` to the lowest byte of the slot.
    offset: usize,
    words: usize,
}

/// One word of static data: a literal 64-bit value or a `str` value (which
/// expands to an absolute string-pool pointer followed by its byte length).
enum StaticWord {
    Value(u64),
    Str(String),
}

/// Where a variable, field, or array element lives.
#[derive(Clone, Copy, Debug)]
enum Place {
    /// A frame slot: lowest byte at `rbp - offset`.
    Local { offset: usize },
    /// A `static`/`static mut` slot at `label + addend`.
    Static { label: Label, addend: i64 },
    /// A computed address stored in `RBP`-relative frame slot `address_slot`
    /// (plus a word offset `addend`), used for array indexing.
    Dynamic { address_slot: usize, addend: i64 },
}

/// Displacement of one word inside a local slot.
fn slot_disp(offset: usize, word: usize) -> i32 {
    debug_assert!(offset <= i32::MAX as usize);
    -(offset as i32) + (word as i32) * 8
}

/// Labels for one enclosing loop.
#[derive(Clone, Copy)]
struct LoopLabels {
    continue_label: Label,
    break_label: Label,
}

/// Per-function code generation state.
struct FnContext {
    scopes: Vec<BTreeMap<String, Local>>,
    frame_used: usize,
    epilogue: Label,
    loops: Vec<LoopLabels>,
}

impl FnContext {
    fn new(epilogue: Label) -> Self {
        Self {
            scopes: Vec::new(),
            frame_used: 0,
            epilogue,
            loops: Vec::new(),
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(BTreeMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn allocate(&mut self, bytes: usize) -> usize {
        self.frame_used += bytes;
        self.frame_used
    }

    fn declare(&mut self, name: &str, local: Local) {
        self.scopes
            .last_mut()
            .expect("a scope is open")
            .insert(String::from(name), local);
    }

    fn find_local(&self, name: &str) -> Option<Local> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name))
            .copied()
    }
}

struct Generator<'a> {
    asm: Assembler,
    signatures: &'a BTreeMap<String, FnSig>,
    items: &'a BTreeMap<String, ItemInfo>,
    item_order: &'a [String],
    structs: &'a [StructLayout],
    enums: &'a [EnumLayout],
    type_table: &'a [Ty],
    dyn_vtables: &'a BTreeMap<(u32, Ty), Vec<String>>,
    vtable_labels: BTreeMap<(u32, Ty), Label>,
    strings: Vec<(String, Label)>,
    function_labels: BTreeMap<String, Label>,
    item_labels: BTreeMap<String, Label>,
    data_start: Option<usize>,
}

impl Generator<'_> {
    fn emit_function(&mut self, function: &FnDef) {
        let key = qualified_name(&function.module, &function.name);
        let label = self.function_labels[&key];
        let signature = self.signatures[&key].clone();
        self.asm.define(label);
        self.asm.push(Reg::Rbp);
        self.asm.mov_rr(Reg::Rbp, Reg::Rsp);
        let frame_patch = self.asm.sub_rsp_imm32(0);

        let epilogue = self.asm.new_label();
        let mut context = FnContext::new(epilogue);
        context.push_scope();
        let mut register = 0;
        for (parameter, ty) in function.params.iter().zip(&signature.params) {
            let words = ty.words();
            let offset = context.allocate(words * 8);
            for word in 0..words {
                self.asm
                    .mov_rbp_store(ARGUMENT_REGISTERS[register], slot_disp(offset, word));
                register += 1;
            }
            context.declare(&parameter.name, Local { offset, words });
        }

        self.emit_block(&function.body, &mut context);
        context.pop_scope();

        self.asm.define(epilogue);
        self.asm.leave();
        self.asm.ret();

        let frame = (context.frame_used + 15) & !15;
        self.asm.patch_u32(frame_patch, frame as u32);
    }

    fn emit_block(&mut self, block: &Block, context: &mut FnContext) {
        context.push_scope();
        for statement in &block.statements {
            self.emit_statement(statement, context);
        }
        context.pop_scope();
    }

    fn emit_statement(&mut self, statement: &Stmt, context: &mut FnContext) {
        match statement {
            Stmt::Let { name, init, .. } => {
                let words = self.emit_expr(init, context);
                let offset = context.allocate(words * 8);
                self.store_local(offset, words);
                context.declare(name, Local { offset, words });
            }
            Stmt::Assign { target, value } => {
                let target_ty = target.ty;
                let place = self.resolve_place(target, context);
                // Evaluate the complete right-hand side before storing anything,
                // so `p = Point { x: p.y, y: p.x };` reads the old fields.
                let words = self.emit_expr(value, context);
                // A diverging value may disagree with the slot size; that code
                // is unreachable. Reachable stores always match.
                self.store_place(place, words.min(target_ty.words()));
            }
            Stmt::If {
                condition,
                then_block,
                else_block,
            } => {
                self.emit_expr(condition, context);
                let else_label = self.asm.new_label();
                let end_label = self.asm.new_label();
                self.asm.test_rr(Reg::Rax, Reg::Rax);
                self.asm.jcc(Cond::Eq, else_label);
                self.emit_block(then_block, context);
                self.asm.jmp(end_label);
                self.asm.define(else_label);
                if let Some(block) = else_block {
                    self.emit_block(block, context);
                }
                self.asm.define(end_label);
            }
            Stmt::IfLet {
                pattern,
                scrutinee,
                then_block,
                else_block,
            } => {
                let scrutinee_words = scrutinee.ty.words();
                let scrutinee_slot = context.allocate(scrutinee_words * 8);
                self.emit_expr(scrutinee, context);
                self.store_local(scrutinee_slot, scrutinee_words);
                let else_label = self.asm.new_label();
                let end_label = self.asm.new_label();
                let mut bindings = Vec::new();
                self.emit_pattern_test(
                    pattern,
                    scrutinee_slot,
                    scrutinee.ty,
                    else_label,
                    &mut bindings,
                    context,
                );
                context.push_scope();
                for (name, offset, words) in &bindings {
                    context.declare(
                        name,
                        Local {
                            offset: *offset,
                            words: *words,
                        },
                    );
                }
                self.emit_block(then_block, context);
                context.pop_scope();
                self.asm.jmp(end_label);
                self.asm.define(else_label);
                if let Some(block) = else_block {
                    self.emit_block(block, context);
                }
                self.asm.define(end_label);
            }
            Stmt::While {
                condition, body, ..
            } => {
                let start = self.asm.new_label();
                let end = self.asm.new_label();
                self.asm.define(start);
                self.emit_expr(condition, context);
                self.asm.test_rr(Reg::Rax, Reg::Rax);
                self.asm.jcc(Cond::Eq, end);
                context.loops.push(LoopLabels {
                    continue_label: start,
                    break_label: end,
                });
                self.emit_block(body, context);
                context.loops.pop();
                self.asm.jmp(start);
                self.asm.define(end);
            }
            Stmt::WhileLet {
                pattern,
                scrutinee,
                body,
            } => {
                let start = self.asm.new_label();
                let end = self.asm.new_label();
                let scrutinee_words = scrutinee.ty.words();
                let scrutinee_slot = context.allocate(scrutinee_words * 8);
                self.asm.define(start);
                self.emit_expr(scrutinee, context);
                self.store_local(scrutinee_slot, scrutinee_words);
                let mut bindings = Vec::new();
                self.emit_pattern_test(
                    pattern,
                    scrutinee_slot,
                    scrutinee.ty,
                    end,
                    &mut bindings,
                    context,
                );
                context.push_scope();
                for (name, offset, words) in &bindings {
                    context.declare(
                        name,
                        Local {
                            offset: *offset,
                            words: *words,
                        },
                    );
                }
                context.loops.push(LoopLabels {
                    continue_label: start,
                    break_label: end,
                });
                self.emit_block(body, context);
                context.loops.pop();
                context.pop_scope();
                self.asm.jmp(start);
                self.asm.define(end);
            }
            Stmt::For {
                name,
                start,
                end,
                inclusive,
                body,
                ..
            } => {
                let counter_slot = context.allocate(8);
                let end_slot = context.allocate(8);
                let binding_slot = context.allocate(8);
                self.emit_expr(start, context);
                self.store_local(counter_slot, 1);
                self.emit_expr(end, context);
                self.store_local(end_slot, 1);

                let check_label = self.asm.new_label();
                let increment_label = self.asm.new_label();
                let end_label = self.asm.new_label();
                let Ty::Int(loop_int) = start.ty else {
                    unreachable!("checker validated `for` range type")
                };

                self.asm.define(check_label);
                self.asm.mov_rbp_load(Reg::Rax, slot_disp(counter_slot, 0));
                self.asm.mov_rbp_load(Reg::Rcx, slot_disp(end_slot, 0));
                self.asm.cmp_rr(Reg::Rax, Reg::Rcx);
                let break_condition = match (loop_int.is_signed(), *inclusive) {
                    (true, false) => Cond::Ge,
                    (false, false) => Cond::AboveEq,
                    (true, true) => Cond::Gt,
                    (false, true) => Cond::Above,
                };
                self.asm.jcc(break_condition, end_label);

                // Bind the loop variable to this iteration's counter value.
                self.asm.mov_rbp_load(Reg::Rax, slot_disp(counter_slot, 0));
                self.asm.mov_rbp_store(Reg::Rax, slot_disp(binding_slot, 0));

                context.push_scope();
                if name != "_" {
                    context.declare(
                        name,
                        Local {
                            offset: binding_slot,
                            words: 1,
                        },
                    );
                }
                context.loops.push(LoopLabels {
                    continue_label: increment_label,
                    break_label: end_label,
                });
                self.emit_block(body, context);
                context.loops.pop();
                context.pop_scope();

                self.asm.define(increment_label);
                if *inclusive {
                    self.asm.mov_rbp_load(Reg::Rax, slot_disp(counter_slot, 0));
                    self.asm.mov_rbp_load(Reg::Rcx, slot_disp(end_slot, 0));
                    self.asm.cmp_rr(Reg::Rax, Reg::Rcx);
                    self.asm.jcc(Cond::Eq, end_label);
                }
                self.asm.mov_rbp_load(Reg::Rax, slot_disp(counter_slot, 0));
                self.asm.add_ri(Reg::Rax, 1);
                self.normalize(Ty::Int(loop_int));
                self.asm.mov_rbp_store(Reg::Rax, slot_disp(counter_slot, 0));
                self.asm.jmp(check_label);
                self.asm.define(end_label);
            }
            Stmt::Loop { body } => {
                let start = self.asm.new_label();
                let end = self.asm.new_label();
                self.asm.define(start);
                context.loops.push(LoopLabels {
                    continue_label: start,
                    break_label: end,
                });
                self.emit_block(body, context);
                context.loops.pop();
                self.asm.jmp(start);
                self.asm.define(end);
            }
            Stmt::Break { .. } => {
                let labels = *context.loops.last().expect("the checker validated `break`");
                self.asm.jmp(labels.break_label);
            }
            Stmt::Continue { .. } => {
                let labels = *context
                    .loops
                    .last()
                    .expect("the checker validated `continue`");
                self.asm.jmp(labels.continue_label);
            }
            Stmt::Return { value, .. } => {
                if let Some(expr) = value {
                    self.emit_expr(expr, context);
                }
                self.asm.jmp(context.epilogue);
            }
            Stmt::Expr { expr } => {
                self.emit_expr(expr, context);
            }
        }
    }

    /// Emits an expression and returns how many words its value occupies
    /// (0 for `()`, 1 for scalars, 2 for `str`, up to 6 for structs and
    /// enums). Word 0 is left in `RAX`, word 1 in `RDX`, and further words in
    /// `RCX`, `RSI`, `R8`, `R9`.
    fn emit_expr(&mut self, expr: &Expr, context: &mut FnContext) -> usize {
        match &expr.kind {
            ExprKind::Int(value) => {
                self.asm.mov_ri(Reg::Rax, *value as i64);
                1
            }
            ExprKind::Bool(value) => {
                self.asm.mov_ri(Reg::Rax, i64::from(*value));
                1
            }
            ExprKind::Str(value) => {
                let label = self.string_label(value);
                self.asm.lea_rip(Reg::Rax, label);
                let length = u32::try_from(value.len()).expect("string literal fits in u32");
                self.asm.mov_r32_imm32(Reg::Rdx, length);
                2
            }
            ExprKind::Var(name) => {
                if let Some(local) = context.find_local(name) {
                    self.load_local(local.offset, local.words);
                    local.words
                } else {
                    let info = self.items[name].clone();
                    self.emit_item_value(&info, name);
                    info.ty.words()
                }
            }
            ExprKind::Field { .. } | ExprKind::Index { .. } | ExprKind::Deref { .. } => {
                let place = self.resolve_place(expr, context);
                let words = expr.ty.words();
                self.load_place(place, words);
                words
            }
            ExprKind::Ref { expr: inner, .. } => match expr.ty {
                Ty::Slice { .. } => {
                    // `&array` as a slice: address of element 0 plus the
                    // compile-time length.
                    let Ty::Array { length, .. } = inner.ty else {
                        unreachable!("checker validated slice source is an array")
                    };
                    let place = self.resolve_place(inner, context);
                    self.emit_place_address(&place);
                    self.asm.mov_rr(Reg::Rax, Reg::R11);
                    self.asm.mov_ri(Reg::Rdx, i64::from(length));
                    2
                }
                Ty::Dyn { trait_index, .. } => {
                    // `&value` as `&dyn Trait`: address of the concrete value
                    // plus the vtable address.
                    let place = self.resolve_place(inner, context);
                    self.emit_place_address(&place);
                    self.asm.mov_rr(Reg::Rax, Reg::R11);
                    let label = *self
                        .vtable_labels
                        .get(&(trait_index, inner.ty))
                        .expect("checker collected the vtable for this coercion");
                    self.asm.lea_rip(Reg::Rdx, label);
                    2
                }
                _ => {
                    let place = self.resolve_place(inner, context);
                    self.emit_place_address(&place);
                    self.asm.mov_rr(Reg::Rax, Reg::R11);
                    1
                }
            },
            ExprKind::Len { base } => {
                match base.ty {
                    Ty::Array { length, .. } => {
                        // Keep evaluation of the base (it may have side effects),
                        // then report the compile-time length.
                        self.emit_expr(base, context);
                        self.asm.mov_ri(Reg::Rax, i64::from(length));
                    }
                    Ty::Slice { .. } | Ty::Str => {
                        // Fat pointer: word 0 is the data pointer, word 1 the
                        // length.
                        self.emit_expr(base, context);
                        self.asm.mov_rr(Reg::Rax, Reg::Rdx);
                    }
                    _ => unreachable!("checker validated `.len()` base type"),
                }
                1
            }
            ExprKind::StructLiteral { .. } => {
                // Materialize into a temporary slot, then load every word
                // into the return registers.
                let words = expr.ty.words();
                let temporary = context.allocate(words * 8);
                self.emit_struct_into(temporary, expr, context);
                self.load_local(temporary, words);
                words
            }
            ExprKind::EnumValue { .. } => {
                // Materialize into a temporary slot, then load every word
                // into the return registers.
                let words = expr.ty.words();
                let temporary = context.allocate(words * 8);
                self.emit_enum_into(temporary, expr, context);
                self.load_local(temporary, words);
                words
            }
            ExprKind::ArrayLiteral { .. } | ExprKind::ArrayRepeat { .. } => {
                let words = expr.ty.words();
                let temporary = context.allocate(words * 8);
                match &expr.kind {
                    ExprKind::ArrayLiteral { .. } => {
                        self.emit_array_literal_into(temporary, expr, context)
                    }
                    ExprKind::ArrayRepeat { .. } => {
                        self.emit_array_repeat_into(temporary, expr, context)
                    }
                    _ => unreachable!(),
                }
                self.load_local(temporary, words);
                words
            }
            ExprKind::Match { scrutinee, arms } => {
                self.emit_match(expr.ty, scrutinee, arms, context)
            }
            ExprKind::Call { callee, args } => self.emit_call(callee, args, context),
            ExprKind::Unary { op, operand } => {
                self.emit_expr(operand, context);
                match op {
                    UnaryOp::Neg => {
                        self.asm.neg(Reg::Rax);
                        self.normalize(expr.ty);
                    }
                    UnaryOp::Not => {
                        if expr.ty == Ty::Bool {
                            self.asm.test_rr(Reg::Rax, Reg::Rax);
                            self.asm.setcc(Cond::Eq);
                            self.asm.movzx_eax_al();
                        } else {
                            self.asm.not(Reg::Rax);
                            self.normalize(expr.ty);
                        }
                    }
                }
                1
            }
            ExprKind::Binary { op, lhs, rhs } => self.emit_binary(*op, lhs, rhs, expr.ty, context),
            ExprKind::Cast { expr: inner, .. } => {
                self.emit_expr(inner, context);
                self.normalize(expr.ty);
                1
            }
            ExprKind::MethodCall { .. } => {
                unreachable!("method calls are resolved by the checker")
            }
            ExprKind::DynCall {
                receiver,
                method_index,
                args,
            } => {
                // The receiver is a two-word fat pointer: data pointer then
                // vtable pointer. Evaluate everything into frame slots before
                // loading argument registers.
                self.emit_expr(receiver, context);
                let receiver_slot = context.allocate(16);
                self.store_local(receiver_slot, 2);

                let mut argument_slots: Vec<(usize, usize)> = Vec::with_capacity(args.len());
                for argument in args {
                    let words = argument.ty.words();
                    self.emit_expr(argument, context);
                    let slot = context.allocate(words * 8);
                    self.store_local(slot, words);
                    argument_slots.push((slot, words));
                }

                // Parameter 0 is the data pointer.
                self.asm.mov_rbp_load(Reg::Rdi, slot_disp(receiver_slot, 0));
                let mut argument_registers = ARGUMENT_REGISTERS.iter().skip(1);
                for (slot, words) in &argument_slots {
                    for word in 0..*words {
                        let register = *argument_registers
                            .next()
                            .expect("dynamic call arguments fit in registers");
                        self.asm.mov_rbp_load(register, slot_disp(*slot, word));
                    }
                }
                // Load the vtable pointer, then the selected method entry.
                self.asm.mov_rbp_load(Reg::R11, slot_disp(receiver_slot, 1));
                self.asm
                    .mov_mem_reg_load(Reg::R10, Reg::R11, (*method_index as i32) * 8);
                self.asm.call_reg(Reg::R10);
                expr.ty.words()
            }
        }
    }

    /// Resolves a variable or field-access chain to a memory place. Any other
    /// struct-valued rvalue (a struct literal, call result, match result, ...)
    /// is materialized into a fresh temporary frame slot.
    fn resolve_place(&mut self, expr: &Expr, context: &mut FnContext) -> Place {
        match &expr.kind {
            ExprKind::Var(name) => {
                if let Some(local) = context.find_local(name) {
                    Place::Local {
                        offset: local.offset,
                    }
                } else {
                    Place::Static {
                        label: self.item_labels[name],
                        addend: 0,
                    }
                }
            }
            ExprKind::Field { base, field, .. } => {
                // Field access auto-dereferences references (`self.x` inside a
                // `&self`/`&mut self` method).
                let mut base_ty = base.ty;
                while let Ty::Ref { inner, .. } = base_ty {
                    base_ty = self.type_table[inner as usize];
                }
                let Ty::Struct { index, .. } = base_ty else {
                    unreachable!("checker validated field access base")
                };
                let word_offset = self.structs[index as usize]
                    .field(field)
                    .expect("checker validated field name")
                    .word_offset;
                let mut place = self.resolve_place(base, context);
                let mut remaining_ty = base.ty;
                while let Ty::Ref { inner, .. } = remaining_ty {
                    place = match place {
                        Place::Local { offset } => Place::Dynamic {
                            address_slot: offset,
                            addend: 0,
                        },
                        Place::Dynamic {
                            address_slot,
                            addend,
                        } => {
                            let new_slot = context.allocate(8);
                            self.asm.mov_rbp_load(Reg::R11, slot_disp(address_slot, 0));
                            if addend != 0 {
                                self.asm.add_ri(Reg::R11, addend as i32);
                            }
                            self.asm.mov_mem_reg_load(Reg::Rax, Reg::R11, 0);
                            self.asm.mov_rbp_store(Reg::Rax, slot_disp(new_slot, 0));
                            Place::Dynamic {
                                address_slot: new_slot,
                                addend: 0,
                            }
                        }
                        Place::Static { .. } => {
                            unreachable!("statics cannot hold references")
                        }
                    };
                    remaining_ty = self.type_table[inner as usize];
                }
                match place {
                    Place::Local { offset } => {
                        debug_assert!(offset > word_offset * 8);
                        Place::Local {
                            offset: offset - word_offset * 8,
                        }
                    }
                    Place::Static { label, addend } => Place::Static {
                        label,
                        addend: addend + (word_offset as i64) * 8,
                    },
                    Place::Dynamic {
                        address_slot,
                        addend,
                    } => Place::Dynamic {
                        address_slot,
                        addend: addend + (word_offset as i64) * 8,
                    },
                }
            }
            ExprKind::Index { base, index } => match base.ty {
                Ty::Array { length, words, .. } => {
                    let element_words = words / (length as usize);
                    // Evaluate the base first (it is usually a local, but can be a
                    // struct field, nested index, or rvalue materialized into a slot).
                    let base_place = self.resolve_place(base, context);
                    self.emit_expr(index, context);
                    self.asm.mov_rr(Reg::R10, Reg::Rax);
                    self.emit_bounds_check(length);
                    self.emit_place_address(&base_place);
                    self.asm
                        .imul_rri(Reg::R10, Reg::R10, (element_words * 8) as i32);
                    self.asm.add_rr(Reg::R11, Reg::R10);
                    let address_slot = context.allocate(8);
                    self.asm.mov_rbp_store(Reg::R11, slot_disp(address_slot, 0));
                    Place::Dynamic {
                        address_slot,
                        addend: 0,
                    }
                }
                Ty::Slice { element_words, .. } => {
                    // Evaluate the slice value into a temporary slot: word 0 is
                    // the data pointer, word 1 the runtime length.
                    let slice_slot = context.allocate(16);
                    self.emit_expr(base, context);
                    self.store_local(slice_slot, 2);
                    self.emit_expr(index, context);
                    self.asm.mov_rr(Reg::R10, Reg::Rax);
                    self.asm.mov_rbp_load(Reg::R11, slot_disp(slice_slot, 1));
                    self.emit_bounds_check_register();
                    self.asm.mov_rbp_load(Reg::R11, slot_disp(slice_slot, 0));
                    self.asm
                        .imul_rri(Reg::R10, Reg::R10, (element_words * 8) as i32);
                    self.asm.add_rr(Reg::R11, Reg::R10);
                    let address_slot = context.allocate(8);
                    self.asm.mov_rbp_store(Reg::R11, slot_disp(address_slot, 0));
                    Place::Dynamic {
                        address_slot,
                        addend: 0,
                    }
                }
                _ => unreachable!("checker validated index base type"),
            },
            ExprKind::Deref { expr: inner } => {
                // Evaluate the reference pointer into a temporary address slot.
                self.emit_expr(inner, context);
                let address_slot = context.allocate(8);
                self.store_local(address_slot, 1);
                Place::Dynamic {
                    address_slot,
                    addend: 0,
                }
            }
            _ => {
                let words = expr.ty.words();
                let offset = context.allocate(words * 8);
                self.emit_expr(expr, context);
                self.store_local(offset, words);
                Place::Local { offset }
            }
        }
    }

    /// Loads the byte address of `place`'s word 0 into `R11`.
    fn emit_place_address(&mut self, place: &Place) {
        match place {
            Place::Local { offset } => self.asm.lea_rbp(Reg::R11, slot_disp(*offset, 0)),
            Place::Static { label, addend } => {
                self.asm.lea_rip_addend(Reg::R11, *label, *addend);
            }
            Place::Dynamic {
                address_slot,
                addend,
            } => {
                self.asm.mov_rbp_load(Reg::R11, slot_disp(*address_slot, 0));
                if *addend != 0 {
                    self.asm.add_ri(Reg::R11, *addend as i32);
                }
            }
        }
    }

    /// Runtime bounds check: traps with `#UD` when the index in `R10` is not
    /// below `length`. `R11` is used as scratch.
    fn emit_bounds_check(&mut self, length: u32) {
        self.asm.mov_ri(Reg::R11, i64::from(length));
        self.emit_bounds_check_register();
    }

    /// Runtime bounds check with the index in `R10` and the length in `R11`.
    fn emit_bounds_check_register(&mut self) {
        self.asm.cmp_rr(Reg::R10, Reg::R11);
        let in_bounds = self.asm.new_label();
        self.asm.jcc(Cond::Below, in_bounds);
        self.asm.ud2();
        self.asm.define(in_bounds);
    }

    /// Evaluates a struct literal into the frame slot whose lowest word is at
    /// `RBP - dest_offset`.
    fn emit_struct_into(&mut self, dest_offset: usize, expr: &Expr, context: &mut FnContext) {
        let ExprKind::StructLiteral { fields, .. } = &expr.kind else {
            unreachable!("emit_struct_into is only called for struct literals")
        };
        let Ty::Struct { index, .. } = expr.ty else {
            unreachable!("checker validated struct literal type")
        };
        let structure = self.structs[index as usize].clone();
        for init in fields {
            let field = structure
                .field(&init.name)
                .expect("checker validated struct literal field");
            let field_slot = dest_offset - field.word_offset * 8;
            self.emit_expr(&init.value, context);
            self.store_local(field_slot, field.ty.words());
        }
    }

    /// Evaluates an array literal `[e1, ...]` into the frame slot whose lowest
    /// word is at `RBP - dest_offset`.
    fn emit_array_literal_into(
        &mut self,
        dest_offset: usize,
        expr: &Expr,
        context: &mut FnContext,
    ) {
        let ExprKind::ArrayLiteral { elements } = &expr.kind else {
            unreachable!("emit_array_literal_into is only called for array literals")
        };
        let element_words = expr.ty.words() / elements.len();
        for (position, element) in elements.iter().enumerate() {
            let produced = self.emit_expr(element, context);
            let field_slot = dest_offset - position * element_words * 8;
            self.store_local(field_slot, produced.min(element_words));
        }
    }

    /// Evaluates `[value; N]` into a frame slot: the value is evaluated once
    /// and stored into every element position.
    fn emit_array_repeat_into(&mut self, dest_offset: usize, expr: &Expr, context: &mut FnContext) {
        let ExprKind::ArrayRepeat { value, .. } = &expr.kind else {
            unreachable!("emit_array_repeat_into is only called for array repeats")
        };
        let Ty::Array { length, words, .. } = expr.ty else {
            unreachable!("checker validated array repeat type")
        };
        let element_words = words / (length as usize);
        let produced = self.emit_expr(value, context);
        for position in 0..length as usize {
            let field_slot = dest_offset - position * element_words * 8;
            self.store_local(field_slot, produced.min(element_words));
        }
    }

    fn copy_local(&mut self, source: usize, destination: usize, words: usize) {
        for word in 0..words {
            self.asm.mov_rbp_load(Reg::Rax, slot_disp(source, word));
            self.asm
                .mov_rbp_store(Reg::Rax, slot_disp(destination, word));
        }
    }

    fn load_place(&mut self, place: Place, words: usize) {
        match place {
            Place::Local { offset } => self.load_local(offset, words),
            Place::Static { label, addend } => {
                for (word, register) in RETURN_REGISTERS.iter().take(words).enumerate() {
                    self.asm
                        .mov_rip_load(*register, label, addend + (word as i64) * 8);
                }
            }
            Place::Dynamic {
                address_slot,
                addend,
            } => {
                self.asm.mov_rbp_load(Reg::R11, slot_disp(address_slot, 0));
                for (word, register) in RETURN_REGISTERS.iter().take(words).enumerate() {
                    self.asm.mov_mem_reg_load(
                        *register,
                        Reg::R11,
                        addend as i32 + (word as i32) * 8,
                    );
                }
            }
        }
    }

    fn store_place(&mut self, place: Place, words: usize) {
        match place {
            Place::Local { offset } => self.store_local(offset, words),
            Place::Static { label, addend } => {
                for (word, register) in RETURN_REGISTERS.iter().take(words).enumerate() {
                    self.asm
                        .mov_rip_store(*register, label, addend + (word as i64) * 8);
                }
            }
            Place::Dynamic {
                address_slot,
                addend,
            } => {
                self.asm.mov_rbp_load(Reg::R11, slot_disp(address_slot, 0));
                for (word, register) in RETURN_REGISTERS.iter().take(words).enumerate() {
                    self.asm.mov_mem_reg_store(
                        *register,
                        Reg::R11,
                        addend as i32 + (word as i32) * 8,
                    );
                }
            }
        }
    }

    /// Materializes an enum value into the frame slot whose lowest word is at
    /// `RBP - dest_offset`: word 0 is the variant tag, followed by payload
    /// words in declaration order.
    fn emit_enum_into(&mut self, dest_offset: usize, expr: &Expr, context: &mut FnContext) {
        let ExprKind::EnumValue { variant, args, .. } = &expr.kind else {
            unreachable!("emit_enum_into is only called for enum values")
        };
        let Ty::Enum { index, .. } = expr.ty else {
            unreachable!("checker validated enum value type")
        };
        let layout = self.enums[index as usize].clone();
        let variant_index = layout
            .variant_index(variant)
            .expect("checker validated enum variant");
        let variant_layout = &layout.variants[variant_index];

        // Store the tag first: evaluating payload expressions may clobber
        // registers.
        self.asm.mov_ri(Reg::Rax, variant_index as i64);
        self.asm.mov_rbp_store(Reg::Rax, slot_disp(dest_offset, 0));

        for (position, argument) in args.iter().enumerate() {
            let field_ty = variant_layout.fields[position];
            let word_offset = variant_layout.field_offsets[position];
            let field_slot = dest_offset
                .checked_sub(word_offset * 8)
                .expect("payload lies inside the enum slot");
            self.emit_expr(argument, context);
            self.store_local(field_slot, field_ty.words());
        }
    }

    /// Emits the tests for one pattern against a value already stored in a
    /// frame slot. On mismatch, control jumps to `failure_label`. Bindings are
    /// copied into fresh frame slots and appended to `bindings` as
    /// `(name, offset, words)`; the caller declares them in the arm scope.
    fn emit_pattern_test(
        &mut self,
        pattern: &Pattern,
        value_offset: usize,
        value_ty: Ty,
        failure_label: Label,
        bindings: &mut Vec<(String, usize, usize)>,
        context: &mut FnContext,
    ) {
        match pattern {
            Pattern::Wildcard => {}
            Pattern::Binding { name, .. } => {
                let words = value_ty.words();
                let binding_offset = context.allocate(words * 8);
                self.copy_local(value_offset, binding_offset, words);
                bindings.push((name.clone(), binding_offset, words));
            }
            Pattern::Int { value, negated, .. } => {
                let Ty::Int(int) = value_ty else {
                    unreachable!("checker validated integer pattern")
                };
                let bits = if *negated {
                    0u64.wrapping_sub(*value)
                } else {
                    *value
                };
                let canonical = int.normalize(bits);
                self.asm.mov_rbp_load(Reg::Rax, slot_disp(value_offset, 0));
                self.asm.mov_ri(Reg::Rcx, canonical as i64);
                self.asm.cmp_rr(Reg::Rax, Reg::Rcx);
                self.asm.jcc(Cond::Ne, failure_label);
            }
            Pattern::Bool { value, .. } => {
                self.asm.mov_rbp_load(Reg::Rax, slot_disp(value_offset, 0));
                self.asm.mov_ri(Reg::Rcx, i64::from(*value));
                self.asm.cmp_rr(Reg::Rax, Reg::Rcx);
                self.asm.jcc(Cond::Ne, failure_label);
            }
            Pattern::Enum { variant, args, .. } => {
                let Ty::Enum { index, .. } = value_ty else {
                    unreachable!("checker validated enum pattern")
                };
                let layout = self.enums[index as usize].clone();
                let variant_index = layout
                    .variant_index(variant)
                    .expect("checker validated variant name");
                let variant_layout = &layout.variants[variant_index];
                self.asm.mov_rbp_load(Reg::Rax, slot_disp(value_offset, 0));
                self.asm.mov_ri(Reg::Rcx, variant_index as i64);
                self.asm.cmp_rr(Reg::Rax, Reg::Rcx);
                self.asm.jcc(Cond::Ne, failure_label);
                for (position, argument_pattern) in args.iter().enumerate() {
                    let word_offset = variant_layout.field_offsets[position];
                    let field_ty = variant_layout.fields[position];
                    let child_offset = value_offset
                        .checked_sub(word_offset * 8)
                        .expect("payload lies inside the enum slot");
                    self.emit_pattern_test(
                        argument_pattern,
                        child_offset,
                        field_ty,
                        failure_label,
                        bindings,
                        context,
                    );
                }
            }
            Pattern::Struct { fields, .. } => {
                let Ty::Struct { index, .. } = value_ty else {
                    unreachable!("checker validated struct pattern")
                };
                let layout = self.structs[index as usize].clone();
                for field_pattern in fields {
                    let field_layout = layout
                        .field(&field_pattern.name)
                        .expect("checker validated struct pattern field");
                    let child_offset = value_offset
                        .checked_sub(field_layout.word_offset * 8)
                        .expect("field lies inside the struct slot");
                    self.emit_pattern_test(
                        &field_pattern.pattern,
                        child_offset,
                        field_layout.ty,
                        failure_label,
                        bindings,
                        context,
                    );
                }
            }
            Pattern::Array { elements, .. } => {
                let Ty::Array {
                    element,
                    length,
                    words,
                    ..
                } = value_ty
                else {
                    unreachable!("checker validated array pattern")
                };
                let element_words = words / (length as usize);
                let element_ty = self.type_table[element as usize];
                for (position, element_pattern) in elements.iter().enumerate() {
                    let child_offset = value_offset
                        .checked_sub(position * element_words * 8)
                        .expect("element lies inside the array slot");
                    self.emit_pattern_test(
                        element_pattern,
                        child_offset,
                        element_ty,
                        failure_label,
                        bindings,
                        context,
                    );
                }
            }
        }
    }

    /// Compiles a `match` expression: evaluates the scrutinee into a temporary
    /// slot, tests each arm's pattern, binds payload variables into fresh
    /// locals, and leaves the matching arm's result in the return registers.
    fn emit_match(
        &mut self,
        result_ty: Ty,
        scrutinee: &Expr,
        arms: &[MatchArm],
        context: &mut FnContext,
    ) -> usize {
        let scrutinee_words = scrutinee.ty.words();
        let scrutinee_slot = context.allocate(scrutinee_words * 8);
        self.emit_expr(scrutinee, context);
        self.store_local(scrutinee_slot, scrutinee_words);

        let end_label = self.asm.new_label();
        let result_words = result_ty.words();

        for arm in arms {
            let next_arm = self.asm.new_label();
            let mut arm_bindings: Vec<(String, usize, usize)> = Vec::new();
            self.emit_pattern_test(
                &arm.pattern,
                scrutinee_slot,
                scrutinee.ty,
                next_arm,
                &mut arm_bindings,
                context,
            );

            context.push_scope();
            for (name, offset, words) in &arm_bindings {
                context.declare(
                    name,
                    Local {
                        offset: *offset,
                        words: *words,
                    },
                );
            }
            match &arm.body {
                MatchBody::Expr(expr) => {
                    let words = self.emit_expr(expr, context);
                    debug_assert!(words == result_words || expr.ty == Ty::Never);
                }
                MatchBody::Block(block) => {
                    self.emit_block(block, context);
                }
            }
            context.pop_scope();
            self.asm.jmp(end_label);
            self.asm.define(next_arm);
        }

        // The checker proves the match is exhaustive; this trap only guards
        // against an internal inconsistency.
        self.asm.ud2();
        self.asm.define(end_label);
        result_words
    }

    fn emit_item_value(&mut self, info: &ItemInfo, name: &str) {
        let label = self.item_labels[name];
        for (word, register) in RETURN_REGISTERS.iter().take(info.ty.words()).enumerate() {
            self.asm.mov_rip_load(*register, label, (word as i64) * 8);
        }
    }

    /// Emits the `__format(fd, "fmt", args...)` intrinsic.
    ///
    /// Arguments are evaluated left to right into temporary frame slots before
    /// any output is written. Literal segments become direct `write` syscalls;
    /// placeholders call the prelude formatting helpers with `(fd, value)`.
    fn emit_format_call(&mut self, args: &[Expr], context: &mut FnContext) {
        let ExprKind::Str(format_text) = &args[1].kind else {
            unreachable!("checker validated the format string literal")
        };
        let segments =
            parse_format_string(format_text).expect("checker validated the format string");

        self.emit_expr(&args[0], context);
        let fd_slot = context.allocate(8);
        self.store_local(fd_slot, 1);

        let mut argument_slots: Vec<(usize, usize, Ty)> = Vec::new();
        let mut argument_index = 2usize;
        for segment in &segments {
            let FormatSegment::Placeholder(spec) = segment else {
                continue;
            };
            let argument = &args[argument_index];
            argument_index += 1;
            let words = argument.ty.words();
            self.emit_expr(argument, context);
            if !matches!(spec, FormatSpec::Display)
                && let Ty::Int(int) = argument.ty
            {
                self.normalize_unsigned_bits(int);
            }
            let slot = context.allocate(words * 8);
            self.store_local(slot, words);
            argument_slots.push((slot, words, argument.ty));
        }

        let mut placeholder_index = 0usize;
        for segment in &segments {
            match segment {
                FormatSegment::Literal(text) => {
                    if text.is_empty() {
                        continue;
                    }
                    let label = self.string_label(text);
                    self.asm.mov_rbp_load(Reg::Rdi, slot_disp(fd_slot, 0));
                    self.asm.lea_rip(Reg::Rsi, label);
                    self.asm.mov_r32_imm32(
                        Reg::Rdx,
                        u32::try_from(text.len()).expect("literal fits in u32"),
                    );
                    self.asm.mov_r32_imm32(Reg::Rax, 2);
                    self.asm.interrupt(0x80);
                }
                FormatSegment::Placeholder(spec) => {
                    let (slot, words, argument_ty) = argument_slots[placeholder_index];
                    placeholder_index += 1;
                    let helper = match (*spec, argument_ty) {
                        (FormatSpec::Display, Ty::Str) => "write_str",
                        (FormatSpec::Display, Ty::Bool) => "write_bool",
                        (FormatSpec::Display, Ty::Int(int)) if int.is_signed() => "write_i64",
                        (FormatSpec::Display, _) => "write_u64",
                        (FormatSpec::HexLower, _) => "write_hex_lower",
                        (FormatSpec::HexUpper, _) => "write_hex_upper",
                        (FormatSpec::Binary, _) => "write_binary",
                        (FormatSpec::Octal, _) => "write_octal",
                    };
                    self.asm.mov_rbp_load(Reg::Rdi, slot_disp(fd_slot, 0));
                    self.asm.mov_rbp_load(Reg::Rsi, slot_disp(slot, 0));
                    if words == 2 {
                        self.asm.mov_rbp_load(Reg::Rdx, slot_disp(slot, 1));
                    }
                    let function = self.function_labels[helper];
                    self.asm.call(function);
                }
            }
        }
    }

    /// Zero-extends a canonical integer value in `RAX` to its declared width
    /// (used before radix formatting so signed narrow values print their
    /// two's-complement bit pattern, matching Rust's `{:x}`/`{:b}`/`{:o}`).
    fn normalize_unsigned_bits(&mut self, int: IntType) {
        match int.bits() {
            64 => {}
            32 => self.asm.zero_extend_eax(),
            8 | 16 => self.asm.and_ri(Reg::Rax, int.mask() as u32),
            _ => unreachable!("integer widths are 8, 16, 32, or 64"),
        }
    }

    fn emit_binary(
        &mut self,
        op: BinOp,
        lhs: &Expr,
        rhs: &Expr,
        result_ty: Ty,
        context: &mut FnContext,
    ) -> usize {
        match op {
            BinOp::And | BinOp::Or => {
                let shortcut = self.asm.new_label();
                let end = self.asm.new_label();
                self.emit_expr(lhs, context);
                self.asm.test_rr(Reg::Rax, Reg::Rax);
                match op {
                    BinOp::And => self.asm.jcc(Cond::Eq, shortcut),
                    _ => self.asm.jcc(Cond::Ne, shortcut),
                }
                self.emit_expr(rhs, context);
                self.asm.test_rr(Reg::Rax, Reg::Rax);
                self.asm.setcc(Cond::Ne);
                self.asm.movzx_eax_al();
                self.asm.jmp(end);
                self.asm.define(shortcut);
                self.asm.mov_ri(Reg::Rax, i64::from(op == BinOp::Or));
                self.asm.define(end);
                1
            }
            BinOp::Shl | BinOp::Shr => {
                self.emit_expr(lhs, context);
                self.asm.push(Reg::Rax);
                self.emit_expr(rhs, context);
                self.asm.mov_rr(Reg::Rcx, Reg::Rax);
                self.asm.pop(Reg::Rax);
                let Ty::Int(int) = lhs.ty else {
                    unreachable!("checker validated shift operand type")
                };
                if int.bits() < 64 {
                    self.asm.and_r32_imm32(Reg::Rcx, int.shift_mask());
                }
                if op == BinOp::Shl {
                    self.asm.shl_cl(Reg::Rax);
                } else if int.is_signed() {
                    self.asm.sar_cl(Reg::Rax);
                } else {
                    self.asm.shr_cl(Reg::Rax);
                }
                self.normalize(result_ty);
                1
            }
            _ => {
                self.emit_expr(lhs, context);
                self.asm.push(Reg::Rax);
                self.emit_expr(rhs, context);
                self.asm.mov_rr(Reg::Rcx, Reg::Rax);
                self.asm.pop(Reg::Rax);
                match op {
                    BinOp::Add => {
                        self.asm.add_rr(Reg::Rax, Reg::Rcx);
                        self.normalize(result_ty);
                    }
                    BinOp::Sub => {
                        self.asm.sub_rr(Reg::Rax, Reg::Rcx);
                        self.normalize(result_ty);
                    }
                    BinOp::Mul => {
                        self.asm.imul_rr(Reg::Rax, Reg::Rcx);
                        self.normalize(result_ty);
                    }
                    BinOp::Div | BinOp::Rem => {
                        let Ty::Int(int) = lhs.ty else {
                            unreachable!("checker validated division operand type")
                        };
                        if int.is_signed() {
                            self.asm.cqo();
                            self.asm.idiv(Reg::Rcx);
                        } else {
                            self.asm.zero_reg(Reg::Rdx);
                            self.asm.div(Reg::Rcx);
                        }
                        if op == BinOp::Rem {
                            self.asm.mov_rr(Reg::Rax, Reg::Rdx);
                        }
                        self.normalize(result_ty);
                    }
                    BinOp::BitAnd => self.asm.and_rr(Reg::Rax, Reg::Rcx),
                    BinOp::BitOr => self.asm.or_rr(Reg::Rax, Reg::Rcx),
                    BinOp::BitXor => self.asm.xor_rr(Reg::Rax, Reg::Rcx),
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        self.asm.cmp_rr(Reg::Rax, Reg::Rcx);
                        let signed = matches!(lhs.ty, Ty::Int(int) if int.is_signed());
                        let condition = match op {
                            BinOp::Eq => Cond::Eq,
                            BinOp::Ne => Cond::Ne,
                            BinOp::Lt if signed => Cond::Lt,
                            BinOp::Lt => Cond::Below,
                            BinOp::Le if signed => Cond::Le,
                            BinOp::Le => Cond::BelowEq,
                            BinOp::Gt if signed => Cond::Gt,
                            BinOp::Gt => Cond::Above,
                            BinOp::Ge if signed => Cond::Ge,
                            _ => Cond::AboveEq,
                        };
                        self.asm.setcc(condition);
                        self.asm.movzx_eax_al();
                    }
                    BinOp::And | BinOp::Or | BinOp::Shl | BinOp::Shr => unreachable!(),
                }
                1
            }
        }
    }

    fn emit_call(&mut self, callee: &str, args: &[Expr], context: &mut FnContext) -> usize {
        if callee == "__format" {
            self.emit_format_call(args, context);
            return 0;
        }
        if let Some(signature) = builtin_signature(callee) {
            if callee == "__syscall6" {
                self.emit_expr(&args[0], context);
                self.asm.push(Reg::Rax);
                for argument in &args[1..] {
                    self.emit_expr(argument, context);
                    self.asm.push(Reg::Rax);
                }
                for register in [Reg::R9, Reg::R8, Reg::R10, Reg::Rdx, Reg::Rsi, Reg::Rdi] {
                    self.asm.pop(register);
                }
                self.asm.pop(Reg::Rax);
                self.asm.interrupt(0x80);
                return signature.ret.words();
            }
            let words = self.push_arguments(args, context);
            self.pop_arguments(words);
            if callee == "__write_byte" {
                // fd is in RDI, byte in RSI. Put the byte on the stack and
                // write its low byte with syscall 2 (`write`).
                self.asm.push(Reg::Rsi);
                self.asm.mov_rr(Reg::Rsi, Reg::Rsp);
                self.asm.mov_r32_imm32(Reg::Rdx, 1);
                self.asm.mov_r32_imm32(Reg::Rax, 2);
                self.asm.interrupt(0x80);
                self.asm.pop(Reg::Rcx);
                return signature.ret.words();
            }
            let number = match callee {
                "__write" => 2,
                "__exit" => 1,
                _ => unreachable!("every other builtin takes the syscall path above"),
            };
            self.asm.mov_r32_imm32(Reg::Rax, number);
            self.asm.interrupt(0x80);
            if callee == "__exit" {
                // The kernel either terminates the process or returns an
                // error; either way there is no Rustix process to continue in.
                self.asm.ud2();
            }
            return signature.ret.words();
        }
        let words = self.push_arguments(args, context);
        self.pop_arguments(words);
        self.asm.call(self.function_labels[callee]);
        self.signatures[callee].ret.words()
    }

    /// Evaluates arguments left to right onto the stack and returns the total
    /// number of words pushed. Unit (`()`) arguments occupy zero words.
    fn push_arguments(&mut self, args: &[Expr], context: &mut FnContext) -> usize {
        let mut words = 0;
        for argument in args {
            let argument_words = self.emit_expr(argument, context);
            for register in RETURN_REGISTERS.iter().take(argument_words) {
                self.asm.push(*register);
            }
            words += argument_words;
        }
        words
    }

    /// Pops argument words into registers in reverse push order. Words beyond
    /// the register file can only come from unreachable diverging arguments;
    /// they are discarded to keep the stack balanced.
    fn pop_arguments(&mut self, words: usize) {
        let in_registers = words.min(ARGUMENT_REGISTERS.len());
        for index in (0..in_registers).rev() {
            self.asm.pop(ARGUMENT_REGISTERS[index]);
        }
        for _ in in_registers..words {
            self.asm.pop(Reg::Rax);
        }
    }

    /// Reduces the canonical value in `RAX` to `ty`'s 64-bit representation.
    fn normalize(&mut self, ty: Ty) {
        let Ty::Int(int) = ty else { return };
        let bits = int.bits();
        if bits == 64 {
            return;
        }
        if int.is_signed() {
            let shift = (64 - bits) as u8;
            self.asm.shl_ri(Reg::Rax, shift);
            self.asm.sar_ri(Reg::Rax, shift);
        } else if bits == 32 {
            self.asm.zero_extend_eax();
        } else {
            self.asm.and_ri(Reg::Rax, int.mask() as u32);
        }
    }

    fn store_local(&mut self, offset: usize, words: usize) {
        for (word, register) in RETURN_REGISTERS.iter().take(words).enumerate() {
            self.asm.mov_rbp_store(*register, slot_disp(offset, word));
        }
    }

    fn load_local(&mut self, offset: usize, words: usize) {
        for (word, register) in RETURN_REGISTERS.iter().take(words).enumerate() {
            self.asm.mov_rbp_load(*register, slot_disp(offset, word));
        }
    }

    fn emit_entry_stub(&mut self, entry: Label, main_ret: Ty) {
        self.asm.define(entry);
        self.asm.and_rsp_imm8(-16);
        self.asm.call(self.function_labels["main"]);
        match main_ret {
            Ty::Int(IntType::I64) => self.asm.mov_rr(Reg::Rdi, Reg::Rax),
            Ty::Unit | Ty::Never => self.asm.zero_reg(Reg::Rdi),
            _ => unreachable!("main return type is restricted by the checker"),
        }
        self.asm.mov_r32_imm32(Reg::Rax, 1);
        self.asm.interrupt(0x80);
        self.asm.ud2();
    }

    fn emit_static_data(&mut self) {
        // Ensure every string referenced by an item is in the string pool.
        for name in self.item_order {
            let value = self.items[name].value.clone();
            self.collect_const_strings(&value);
        }
        if !self.strings.is_empty() {
            self.asm.align_to(8);
            for (text, label) in &self.strings {
                self.asm.define(*label);
                for byte in text.as_bytes() {
                    self.asm.byte(*byte);
                }
            }
        }
        // Vtables live in the read-only tail of the text segment after all
        // function labels are defined. Each entry is the absolute address of a
        // concrete method function.
        let vtables: Vec<(Label, Vec<String>)> = self
            .vtable_labels
            .iter()
            .map(|(key, label)| (*label, self.dyn_vtables[key].clone()))
            .collect();
        for (label, methods) in vtables {
            self.asm.align_to(8);
            self.asm.define(label);
            for function_key in methods {
                let function_label = self.function_labels[&function_key];
                let address = USER_BASE + self.asm.offset_of(function_label);
                self.asm.raw_u64(address);
            }
        }
        // Constants and immutable statics live in the read-only tail of the
        // text segment.
        for name in self.item_order {
            if self.items[name].kind == ItemKind::StaticMut {
                continue;
            }
            let info = self.items[name].clone();
            let label = self.item_labels[name];
            self.asm.align_to(8);
            self.asm.define(label);
            self.emit_static_words(&info);
        }
        // Mutable statics live in a separate read/write data segment aligned
        // to a page boundary. Labels live in the same assembler buffer, so
        // RIP-relative references resolve with the virtual layout.
        let has_mutable = self
            .item_order
            .iter()
            .any(|name| self.items[name].kind == ItemKind::StaticMut);
        if has_mutable {
            self.asm.align_to(PAGE_SIZE as usize);
            self.data_start = Some(self.asm.len());
            for name in self.item_order {
                if self.items[name].kind != ItemKind::StaticMut {
                    continue;
                }
                let info = self.items[name].clone();
                let label = self.item_labels[name];
                self.asm.align_to(8);
                self.asm.define(label);
                self.emit_static_words(&info);
            }
        }
    }

    fn collect_const_strings(&mut self, value: &ConstValue) {
        match value {
            ConstValue::Str(text) => {
                self.string_label(text);
            }
            ConstValue::Struct(values) | ConstValue::Array(values) => {
                for value in values {
                    self.collect_const_strings(value);
                }
            }
            ConstValue::Enum { fields, .. } => {
                for value in fields {
                    self.collect_const_strings(value);
                }
            }
            ConstValue::Int(_) | ConstValue::Bool(_) => {}
        }
    }

    fn emit_static_words(&mut self, info: &ItemInfo) {
        let mut words = Vec::new();
        self.flatten_const_words(info.ty, &info.value, &mut words);
        for word in words {
            match word {
                StaticWord::Value(value) => self.asm.raw_u64(value),
                StaticWord::Str(text) => {
                    let label = self
                        .strings
                        .iter()
                        .find(|(existing, _)| *existing == text)
                        .map(|(_, label)| *label)
                        .expect("string pool was filled before static emission");
                    let address = USER_BASE + self.asm.offset_of(label);
                    self.asm.raw_u64(address);
                    self.asm.raw_u64(text.len() as u64);
                }
            }
        }
    }

    /// Flattens a constant value into its exact memory words: struct fields and
    /// array elements in declaration order, enum tag followed by the active
    /// variant's payload and zero padding up to the layout's maximum payload.
    fn flatten_const_words(&self, ty: Ty, value: &ConstValue, out: &mut Vec<StaticWord>) {
        match (ty, value) {
            (Ty::Int(_), ConstValue::Int(bits)) => out.push(StaticWord::Value(*bits)),
            (Ty::Bool, ConstValue::Bool(value)) => out.push(StaticWord::Value(u64::from(*value))),
            (Ty::Str, ConstValue::Str(text)) => out.push(StaticWord::Str(text.clone())),
            (Ty::Struct { index, .. }, ConstValue::Struct(fields)) => {
                let structure = &self.structs[index as usize];
                debug_assert_eq!(fields.len(), structure.fields.len());
                for (field, field_value) in structure.fields.iter().zip(fields) {
                    self.flatten_const_words(field.ty, field_value, out);
                }
            }
            (Ty::Enum { index, .. }, ConstValue::Enum { tag, fields }) => {
                let layout = &self.enums[index as usize];
                out.push(StaticWord::Value(u64::from(*tag)));
                debug_assert!((*tag as usize) < layout.variants.len());
                let variant = &layout.variants[*tag as usize];
                debug_assert_eq!(fields.len(), variant.fields.len());
                let mut payload_words = 0usize;
                for (field_ty, field_value) in variant.fields.iter().zip(fields) {
                    self.flatten_const_words(*field_ty, field_value, out);
                    payload_words += field_ty.words();
                }
                for _ in payload_words..layout.max_payload_words {
                    out.push(StaticWord::Value(0));
                }
            }
            (
                Ty::Array {
                    element, length, ..
                },
                ConstValue::Array(elements),
            ) => {
                let element_ty = self.type_table[element as usize];
                debug_assert_eq!(elements.len(), length as usize);
                for element_value in elements.iter().take(length as usize) {
                    self.flatten_const_words(element_ty, element_value, out);
                }
            }
            _ => unreachable!("checker validated constant value against its type"),
        }
    }

    fn string_label(&mut self, text: &str) -> Label {
        if let Some((_, label)) = self.strings.iter().find(|(existing, _)| existing == text) {
            return *label;
        }
        let label = self.asm.new_label();
        self.strings.push((String::from(text), label));
        label
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::analyze;
    use crate::parser::parse_source;
    use alloc::format;

    fn compile_text(program: &str) -> Vec<u8> {
        let source = format!("{}{}", "fn print(s: str) { __write(1, s); }\n", program);
        let mut parsed = parse_source(&source).expect("parses");
        let analysis = analyze(&mut parsed).expect("checks");
        let image = generate(&parsed, &analysis).expect("generates");
        // The single PT_LOAD text segment starts at file offset 0x1000.
        image[0x1000..].to_vec()
    }

    /// Compiles with the full compiler prelude (needed by `__format`, whose
    /// lowering calls the prelude formatting helpers).
    fn compile_prelude_text(program: &str) -> Vec<u8> {
        let source = format!("{}{}", crate::PRELUDE, program);
        let mut parsed = parse_source(&source).expect("parses");
        let analysis = analyze(&mut parsed).expect("checks");
        let image = generate(&parsed, &analysis).expect("generates");
        image[0x1000..].to_vec()
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    #[test]
    fn emits_frame_prologue_and_epilogue() {
        let text = compile_text("fn main() { }");
        // push rbp; mov rbp, rsp; ...
        assert!(contains(&text, &[0x55, 0x48, 0x89, 0xe5]));
        // leave; ret
        assert!(contains(&text, &[0xc9, 0xc3]));
    }

    #[test]
    fn entry_stub_aligns_stack_and_exits() {
        let text = compile_text("fn main() { }");
        // and rsp, -16 ... int 0x80; ud2
        assert!(contains(&text, &[0x48, 0x83, 0xe4, 0xf0]));
        assert!(contains(&text, &[0xcd, 0x80, 0x0f, 0x0b]));
    }

    #[test]
    fn emits_string_literal_in_rodata() {
        let text = compile_text("fn main() { print(\"hello, rustz\"); }");
        assert!(contains(&text, b"hello, rustz"));
    }

    #[test]
    fn deduplicates_identical_strings() {
        let text = compile_text("fn main() { print(\"same\"); print(\"same\"); }");
        let occurrences = text.windows(4).filter(|window| *window == b"same").count();
        assert_eq!(occurrences, 1);
    }

    #[test]
    fn output_is_deterministic() {
        assert_eq!(
            compile_text("fn main() -> i64 { return 1 + 2 * 3; }"),
            compile_text("fn main() -> i64 { return 1 + 2 * 3; }")
        );
    }

    #[test]
    fn compiles_all_operators() {
        let program = "\
fn main() -> i64 {
    let mut x = 1 + 2 - 3 * 4 / 5 % 6;
    x = x & 7 | 8 ^ 9;
    x = x << 1 >> 2;
    let b = 1 < 2 && 3 <= 4 || 5 > 6 && 7 >= 8;
    if b { x = -x; }
    while x > 0 { x = x - 1; }
    return x;
}";
        let text = compile_text(program);
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_str_parameters_and_returns() {
        let text = compile_text(
            "fn echo(s: str) -> str { return s; } fn main() { print(echo(\"round trip\")); }",
        );
        assert!(contains(&text, b"round trip"));
    }

    #[test]
    fn compiles_typed_integer_operations() {
        let text = compile_text(
            "\
fn main() -> i64 {
    let a: u8 = 250;
    let b: i32 = -3;
    let c: u32 = 0xffff_ffff;
    let d: u8 = (a + 10) ^ (b as u8);
    return (d + (c >> 24) as u8) as i64;
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn unit_arguments_do_not_push_words() {
        // If a zero-word argument were pushed, the following call would
        // read misaligned arguments; here we just ensure the program compiles.
        let text = compile_text("fn take(u: ()) {} fn main() { take(print(\"\")); }");
        assert!(contains(&text, &[0xcd, 0x80]));
    }

    #[test]
    fn mutable_static_creates_a_writable_data_segment() {
        let text = compile_text("static mut X: u64 = 0x1122334455667788; fn main() { X = X + 1; }");
        assert!(contains(
            &text,
            &[0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11]
        ));
        assert!(contains(&text, &[0x48, 0x8b, 0x05])); // mov rax, [rip+...]
        assert!(contains(&text, &[0x48, 0x89, 0x05])); // mov [rip+...], rax
    }

    #[test]
    fn compiles_struct_construction_and_field_access() {
        let text = compile_text(
            "\
struct Point { x: i64, y: i64 }

fn main() -> i64 {
    let mut p = Point { x: 1, y: 2 };
    p.x = p.x + p.y;
    let copy = p;
    return copy.x;
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_nested_struct_fields() {
        let text = compile_text(
            "\
struct Inner { value: u8, label: str }
struct Outer { head: i64, inner: Inner }

fn main() -> i64 {
    let mut outer = Outer { head: 1, inner: Inner { value: 2, label: \"nested\" } };
    outer.inner.value = outer.inner.value + 5;
    return outer.head + outer.inner.value as i64;
}",
        );
        assert!(contains(&text, b"nested"));
    }

    #[test]
    fn struct_field_offsets_use_distinct_frame_displacements() {
        let text = compile_text(
            "struct Pair { a: i64, b: i64 } fn main() -> i64 { let p = Pair { a: 11, b: 22 }; return p.a + p.b; }",
        );
        // Field loads are RBP-relative with the disp32 form (0x85 = modrm for rax).
        assert!(contains(&text, &[0x48, 0x8b, 0x85]));
    }

    #[test]
    fn compiles_enum_construction_and_match() {
        let text = compile_text(
            "\
enum Option { None, Some(i64) }

fn unwrap_or(opt: Option, fallback: i64) -> i64 {
    return match opt {
        Option::Some(value) => value,
        Option::None => fallback,
    };
}

fn main() -> i64 {
    return unwrap_or(Option::Some(3), 0) + unwrap_or(Option::None, 4);
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_match_on_bool_and_integers() {
        let text = compile_text(
            "\
fn choose(value: i64) -> i64 {
    let a = match value { -1 => 10, 0 => 20, _ => 30 };
    let b = match true { true => 1, false => 0 };
    return a + b;
}

fn main() -> i64 { return choose(-1); }",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_match_with_str_payload() {
        let text = compile_text(
            "\
enum Message { Text(str), Empty }

fn main() {
    let message = Message::Text(\"payload text\");
    print(match message { Message::Text(text) => text, Message::Empty => \"\" });
}",
        );
        assert!(contains(&text, b"payload text"));
    }

    #[test]
    fn compiles_match_with_struct_payload_and_block_arms() {
        let text = compile_text(
            "\
struct Point { x: i64, y: i64 }
enum Shape { Point(Point), Empty }

fn main() -> i64 {
    let shape = Shape::Point(Point { x: 2, y: 3 });
    match shape {
        Shape::Point(p) => { print(\"point\"); }
        Shape::Empty => { print(\"empty\"); }
    };
    return match shape { Shape::Point(p) => p.x + p.y, Shape::Empty => 0 };
}",
        );
        assert!(contains(&text, b"point"));
        assert!(contains(&text, b"empty"));
    }

    #[test]
    fn compiles_struct_with_enum_field() {
        let text = compile_text(
            "\
enum Color { Red, Green(i64) }
struct Paint { color: Color, width: u8 }

fn main() -> i64 {
    let mut paint = Paint { color: Color::Green(7), width: 2 };
    paint.color = Color::Red;
    return match paint.color { Color::Green(v) => v, Color::Red => 0 };
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_generic_functions_and_structs() {
        let text = compile_text(
            "\
struct Pair<T, U> { first: T, second: U }
fn identity<T>(value: T) -> T { return value; }
fn make_pair<A, B>(first: A, second: B) -> Pair<A, B> { return Pair { first, second }; }
fn main() -> i64 {
    let a = identity(7);
    let b = identity(true);
    let p = make_pair(3, b);
    let q: Pair<u8, i64> = Pair { first: 250, second: -5 };
    if b { return a + p.first + q.second; }
    return 0;
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_generic_enums_and_patterns() {
        let text = compile_text(
            "\
enum Maybe<T> { Nothing, Just(T) }
fn wrap<T>(value: T) -> Maybe<T> { return Maybe::Just(value); }
fn unwrap_or<T>(value: Maybe<T>, fallback: T) -> T {
    return match value {
        Maybe::Just(inner) => inner,
        Maybe::Nothing => fallback,
    };
}
fn main() -> i64 {
    let value = wrap(5);
    let nothing: Maybe<i64> = Maybe::Nothing;
    return unwrap_or(value, 0) + unwrap_or(nothing, -1);
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_generic_slice_functions() {
        let text = compile_text(
            "\
fn first<T>(values: &[T]) -> T { return values[0]; }
fn main() -> i64 {
    let numbers = [3, 4, 5];
    let words = [\"a\", \"b\"];
    return first(&numbers) + first(&words).len() as i64;
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_nested_enum_payload() {
        let text = compile_text(
            "\
enum Inner { Value(i64), Empty }
enum Outer { Wrap(Inner), Nothing }

fn main() -> i64 {
    let outer = Outer::Wrap(Inner::Value(9));
    return match outer {
        Outer::Wrap(inner) => match inner { Inner::Value(v) => v, Inner::Empty => 0 },
        Outer::Nothing => 0,
    };
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_struct_parameters_and_returns() {
        let text = compile_text(
            "\
struct Point { x: i64, y: i64 }
struct Segment { start: Point, end: Point }

fn make(x: i64, y: i64) -> Point {
    return Point { x, y };
}

fn add(a: Point, b: Point) -> Point {
    return Point { x: a.x + b.x, y: a.y + b.y };
}

fn midpoint(segment: Segment) -> Point {
    return add(segment.start, segment.end);
}

fn main() -> i64 {
    let segment = Segment { start: make(1, 2), end: make(3, 4) };
    let mid = midpoint(segment);
    return mid.x + mid.y;
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_nested_patterns_and_if_let() {
        let text = compile_text(
            "\
struct Point { x: i64, y: i64 }
enum Inner { Value(i64), Empty }
enum Outer { Wrap(Inner), Nothing }

fn main() -> i64 {
    let outer = Outer::Wrap(Inner::Value(7));
    if let Outer::Wrap(Inner::Value(v)) = outer {
        print(\"nested if let\");
        return v;
    } else {
        return 0;
    }
}",
        );
        assert!(contains(&text, b"nested if let"));
    }

    #[test]
    fn compiles_struct_patterns_and_struct_valued_match() {
        let text = compile_text(
            "\
struct Point { x: i64, y: i64 }

fn make(flag: bool) -> Point {
    return match flag {
        true => Point { x: 1, y: 2 },
        false => Point { x: 3, y: 4 },
    };
}

fn main() -> i64 {
    let p = make(true);
    return match p {
        Point { x, y } => x + y,
    };
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_literal_patterns_nested_in_enum_payloads() {
        let text = compile_text(
            "\
enum Option { None, Some(i64) }
fn main() -> i64 {
    let opt = Option::Some(5);
    return match opt {
        Option::Some(5) => 1,
        Option::Some(_) => 2,
        Option::None => 3,
    };
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_array_literals_indexing_and_assignment() {
        let text = compile_text(
            "\
fn main() -> i64 {
    let mut values = [10, 20, 30];
    values[1] = values[0] + values[2];
    let copy = values;
    return copy[1];
}",
        );
        // Bounds check: unsigned compare + conditional branch + ud2.
        assert!(contains(&text, &[0x0f, 0x82])); // jb
        assert!(contains(&text, &[0x0f, 0x0b])); // ud2
    }

    #[test]
    fn compiles_array_repeat_and_nested_arrays() {
        let text = compile_text(
            "\
struct Buffer { data: [u8; 4], len: usize }
enum Payload { Data([u16; 2]), Empty }

fn main() -> i64 {
    let zeros: [i64; 4] = [0; 4];
    let mut grid: [[u8; 2]; 2] = [[1, 2], [3, 4]];
    grid[1][0] = 9;
    let mut buffer = Buffer { data: [7; 4], len: 2 };
    buffer.data[1] = grid[1][0];
    let payload = Payload::Data([11, 12]);
    return zeros[3] + buffer.data[1] as i64
        + match payload { Payload::Data(pair) => pair[1] as i64, Payload::Empty => 0 };
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_array_parameters_returns_and_struct_elements() {
        let text = compile_text(
            "\
struct Point { x: i64, y: i64 }
struct Pair { points: [Point; 2], count: u8 }

fn sum_points(points: [Point; 2]) -> i64 {
    return points[0].x + points[0].y + points[1].x + points[1].y;
}

fn make_points() -> [Point; 2] {
    return [Point { x: 1, y: 2 }, Point { x: 3, y: 4 }];
}

fn main() -> i64 {
    let mut pair = Pair { points: make_points(), count: 2 };
    pair.points[1].x = 10;
    return sum_points(pair.points);
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_array_bound_in_match_and_if_let() {
        let text = compile_text(
            "\
fn main() -> i64 {
    let values = [1, 2, 3];
    if let copy = values {
        return match copy { same => same[2] };
    }
    return 0;
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_aggregate_const_and_static_items() {
        let text = compile_text(
            "\
struct Point { x: i64, y: i64 }
enum Status { Idle, Busy(i64) }
const ORIGIN: Point = Point { x: 1, y: 2 };
const TABLE: [i64; 3] = [4, 5, 6];
const LABEL: str = \"label\";
const BUSY: Status = Status::Busy(9);
static mut COUNTER: Point = Point { x: 0, y: 0 };
fn main() -> i64 {
    COUNTER.x = ORIGIN.x + TABLE[1];
    COUNTER.y = LABEL.len() as i64;
    let status = match BUSY {
        Status::Busy(v) => v,
        Status::Idle => 0,
    };
    return COUNTER.x + COUNTER.y + status;
}",
        );
        assert!(contains(&text, b"label"));
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_array_patterns() {
        let text = compile_text(
            "\
struct Point { data: [i64; 2] }
enum Payload { Data([i64; 2]), Empty }
fn main() -> i64 {
    let values = [1, 2, 3];
    let first = match values {
        [first, _, _] => first,
    };
    let point = Point { data: [3, 4] };
    let field = match point {
        Point { data: [x, y] } => x + y,
    };
    let payload = Payload::Data([8, 9]);
    let from_enum = match payload {
        Payload::Data([a, b]) => a + b,
        Payload::Empty => 0,
    };
    let nested = [[1, 2], [3, 4]];
    let nested_sum = match nested {
        [[a, b], [c, d]] => a + b + c + d,
    };
    return first + field + from_enum + nested_sum;
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_format_intrinsic() {
        let text = compile_prelude_text(
            "\
fn main() {
    let narrow: i8 = -1;
    __format(1, \"rustz: format={} hex={:x} upper={:X} bin={:b} oct={:o} bool={} text={}\\n\", -42, 255, 255, 5, 8, true, \"ok\");
    __format(1, \"narrow={:x} braces={{}}\\n\", narrow);
}",
        );
        assert!(contains(&text, b"rustz: format="));
        assert!(contains(&text, b"narrow="));
    }

    #[test]
    fn compiles_traits_bounds_and_methods() {
        let text = compile_text(
            "\
trait Score {
    fn score(self) -> i64;
    fn add(&self, delta: i64) -> i64;
    fn bump(&mut self);
}
struct Point { x: i64, y: i64 }
impl Score for Point {
    fn score(self) -> i64 { return self.x + self.y; }
    fn add(&self, delta: i64) -> i64 { return self.x + self.y + delta; }
    fn bump(&mut self) { self.x = self.x + 1; }
}
impl Point {
    fn product(self) -> i64 { return self.x * self.y; }
}
fn describe<T: Score>(value: T) -> i64 { return value.score(); }
fn bump_value<T: Score>(value: &mut T) { value.bump(); }
fn main() -> i64 {
    let mut point = Point { x: 2, y: 3 };
    let a = describe(point);
    let b = point.add(4);
    let c = point.product();
    bump_value(&mut point);
    let r = &point;
    let d = r.add(1);
    return a + b + c + d;
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_rvalue_array_indexing() {
        let text = compile_text(
            "fn make() -> [i64; 3] { return [4, 5, 6]; } fn main() -> i64 { return make()[1] + [7, 8][0]; }",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_references_and_mutable_references() {
        let text = compile_text(
            "\
struct Point { x: i64, y: i64 }
static MAGIC: i64 = 7;

fn increment(value: &mut i64) {
    *value = *value + 1;
}

fn move_x(point: &mut Point, dx: i64) {
    (*point).x = (*point).x + dx;
}

fn read(value: &i64) -> i64 {
    return *value;
}

fn main() -> i64 {
    let mut counter = 1;
    increment(&mut counter);
    let mut point = Point { x: 2, y: 3 };
    move_x(&mut point, 5);
    let reference = &counter;
    let magic = &MAGIC;
    return read(reference) + point.x + *magic;
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_slices_with_len_and_bounds_checks() {
        let text = compile_text(
            "\
struct Point { x: i64, y: i64 }

fn sum(values: &[i64]) -> i64 {
    let mut total = 0;
    let mut index: usize = 0;
    while index < values.len() {
        total = total + values[index];
        index = index + 1;
    }
    return total;
}

fn fill(values: &mut [i64], value: i64) {
    let mut index: usize = 0;
    while index < values.len() {
        values[index] = value;
        index = index + 1;
    }
}

fn first_word(words: &[str]) -> str {
    return words[0];
}

fn sum_points(points: &[Point]) -> i64 {
    return points[0].x + points[0].y;
}

fn main() -> i64 {
    let mut values = [1, 2, 3, 4];
    fill(&mut values, 5);
    let total = sum(&values);
    let points = [Point { x: 1, y: 2 }];
    let words = [\"a\", \"b\"];
    return total + sum_points(&points) + first_word(&words).len() as i64
        + sum(&[1, 2, 3]);
}",
        );
        // Slice indexing emits the runtime compare + ud2 bounds check.
        assert!(contains(&text, &[0x0f, 0x82])); // jb
        assert!(contains(&text, &[0x0f, 0x0b])); // ud2
    }

    #[test]
    fn compiles_reference_to_array_element_and_field() {
        let text = compile_text(
            "\
struct Buffer { data: [i64; 2], count: i64 }
fn set_first(value: &mut i64, new_value: i64) {
    *value = new_value;
}
fn main() -> i64 {
    let mut values = [1, 2];
    set_first(&mut values[0], 9);
    let mut buffer = Buffer { data: [3, 4], count: 2 };
    set_first(&mut buffer.data[1], 8);
    return values[0] + buffer.data[1];
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_while_let_and_for_loops() {
        let text = compile_text(
            "\
enum Option { None, Some(i64) }

fn main() -> i64 {
    let mut next = Option::Some(3);
    let mut total = 0;
    while let Option::Some(value) = next {
        if value == 0 {
            next = Option::None;
        } else {
            next = Option::Some(value - 1);
        }
        total = total + value;
    }
    for index in 0..4 {
        if index == 1 {
            continue;
        }
        if index == 3 {
            break;
        }
        total = total + index;
    }
    for index in 0..=2 {
        total = total + index;
    }
    for _ in 0..2 {
        total = total + 1;
    }
    return total;
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_write_byte_intrinsic() {
        let text = compile_text(
            "\
fn main() {
    let count = __write_byte(1, 65);
    __write_byte(2, 10);
}",
        );
        // The __write_byte syscall setup stores the byte on the stack and
        // issues write (syscall 2).
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_modules_with_duplicate_function_names() {
        let text = compile_text(
            "\
mod alpha {
    fn local() -> i64 { return 10; }
    pub fn value() -> i64 { return local(); }
}
mod beta {
    fn local() -> i64 { return 20; }
    pub fn value() -> i64 { return local(); }
}
fn main() -> i64 { return alpha::value() + beta::value(); }",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_modules_with_types_imports_and_statics() {
        let text = compile_text(
            "\
mod model {
    pub struct Point { pub x: i64, pub y: i64 }
    pub enum Status { Idle, Busy(i64) }
    pub static mut COUNT: i64 = 0;
    pub fn bump() { COUNT = COUNT + 1; }
}
mod use_site {
    use crate::model::Point;
    pub fn sum(point: Point) -> i64 { return point.x + point.y; }
}
fn main() -> i64 {
    model::bump();
    let point = model::Point { x: 1, y: 2 };
    let status = model::Status::Busy(use_site::sum(point));
    return match status {
        model::Status::Busy(v) => v + model::COUNT,
        model::Status::Idle => 0,
    };
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_self_default_methods_and_associated_functions() {
        let text = compile_text(
            "\
trait Factory {
    fn create(value: i64) -> Self;
    fn zero() -> Self;
    fn value(&self) -> i64;
    fn doubled(&self) -> i64 { return self.value() * 2; }
}
struct Point { x: i64, y: i64 }
impl Factory for Point {
    fn create(value: i64) -> Self { return Self { x: value, y: value + 1 }; }
    fn zero() -> Self { return Self { x: 0, y: 0 }; }
    fn value(&self) -> i64 { return self.x + self.y; }
}
impl Point {
    fn origin() -> Self { return Self::zero(); }
    fn sum(self) -> i64 { return self.x + self.y; }
}
fn build<T: Factory>(value: i64) -> T { return T::create(value); }
fn main() -> i64 {
    let p = Point::create(2);
    let z = Point::origin();
    let q: Point = build(3);
    if p.doubled() != 10 { return 1; }
    if z.value() != 0 { return 2; }
    return q.sum();
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_generic_impl_blocks() {
        let text = compile_text(
            "\
struct Pair<T, U> { first: T, second: U }
impl<T, U> Pair<T, U> {
    fn first(self) -> T { return self.first; }
    fn make(first: T, second: U) -> Self { return Self { first, second }; }
    fn swap(self) -> Pair<U, T> { return Pair { first: self.second, second: self.first }; }
}
trait Score { fn score(self) -> i64; }
struct N { value: i64 }
impl Score for N { fn score(self) -> i64 { return self.value; } }
impl<T: Score> Score for Pair<T, T> {
    fn score(self) -> i64 { return self.first.score() + self.second.score(); }
}
impl<T: Score> Pair<T, T> {
    fn total(self) -> i64 { return self.first.score() + self.second.score(); }
}
fn main() -> i64 {
    let pair: Pair<N, N> = Pair::make(N { value: 1 }, N { value: 2 });
    let swapped = pair.swap();
    return pair.first().value + swapped.total() + pair.score();
}",
        );
        assert!(!text.is_empty());
    }

    #[test]
    fn compiles_trait_objects_and_dynamic_dispatch() {
        let text = compile_text(
            "\
trait Value { fn value(&self) -> i64; fn scaled(&self, factor: i64) -> i64; }
struct Point { x: i64, y: i64 }
impl Value for Point {
    fn value(&self) -> i64 { return self.x + self.y; }
    fn scaled(&self, factor: i64) -> i64 { return (self.x + self.y) * factor; }
}
struct Other { n: i64 }
impl Value for Other {
    fn value(&self) -> i64 { return self.n * 10; }
    fn scaled(&self, factor: i64) -> i64 { return self.n * factor; }
}
trait Counter { fn bump(&mut self); fn current(&self) -> i64; }
struct Count { value: i64 }
impl Counter for Count {
    fn bump(&mut self) { self.value = self.value + 1; }
    fn current(&self) -> i64 { return self.value; }
}
fn read(value: &dyn Value) -> i64 { return value.value(); }
fn bump(counter: &mut dyn Counter) { counter.bump(); }
fn main() -> i64 {
    let point = Point { x: 1, y: 2 };
    let other = Other { n: 4 };
    let mut object: &dyn Value = &point;
    let a = read(object);
    object = &other;
    let b = read(object);
    let mut count = Count { value: 10 };
    let counter: &mut dyn Counter = &mut count;
    bump(counter);
    counter.bump();
    return a + b + counter.current();
}",
        );
        // Indirect call through the vtable: `call r10` = 41 ff d2.
        assert!(contains(&text, &[0x41, 0xff, 0xd2]));
        assert!(!text.is_empty());
    }
}
