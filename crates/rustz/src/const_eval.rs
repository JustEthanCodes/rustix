//! Compile-time evaluation of `const` and `static` initializers.
//!
//! The evaluator runs over expressions the checker has already typed (every
//! expression carries a concrete [`Ty`]). Its integer semantics mirror the
//! generated code exactly: values are canonical 64-bit patterns for their
//! type, arithmetic wraps at the type's width, shifts mask the count to the
//! type's bit width, and `>>` is arithmetic for signed types and logical for
//! unsigned types.
//!
//! Supported initializer expressions: literals, references to
//! `const`/immutable `static` items (evaluated beforehand in dependency
//! order), unary `-`/`!`, binary operators with
//! short-circuit `&&`/`||`, integer casts, struct literals, enum constructors,
//! array and repeat literals, field access, array indexing, and `.len()`.
//! Function calls, `match`, references, and dereferences are rejected.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::ast::{BinOp, Expr, ExprKind, UnaryOp};
use crate::diag::{Diagnostic, Span};
use crate::types::{ConstValue, EnumLayout, ItemInfo, ItemKind, StructLayout, Ty};

/// Aggregate layout lookups needed by constant evaluation.
pub trait ConstTypes {
    fn struct_layout(&self, index: u32) -> &StructLayout;
    fn enum_layout(&self, index: u32) -> &EnumLayout;
}

/// Read-only declarations the constant evaluator needs for aggregate values.
pub struct ConstContext<'a> {
    pub items: &'a BTreeMap<String, ItemInfo>,
    pub types: &'a dyn ConstTypes,
}

/// Evaluates `expr`, returning a value whose integer bits are already
/// canonical for the expression's type.
pub fn evaluate(expr: &Expr, context: &ConstContext<'_>) -> Result<ConstValue, Diagnostic> {
    match &expr.kind {
        ExprKind::Int(value) => Ok(ConstValue::Int(*value)),
        ExprKind::Bool(value) => Ok(ConstValue::Bool(*value)),
        ExprKind::Str(value) => Ok(ConstValue::Str(value.clone())),
        ExprKind::Var(name) => match context.items.get(name) {
            Some(item) => {
                if item.kind == ItemKind::StaticMut {
                    return Err(Diagnostic::new(
                        format!("cannot read mutable static `{name}` in an initializer"),
                        expr.span,
                    ));
                }
                Ok(item.value.clone())
            }
            None => Err(Diagnostic::new(
                format!("`{name}` is not a constant"),
                expr.span,
            )),
        },
        ExprKind::Unary { op, operand } => {
            let value = evaluate(operand, context)?;
            match op {
                UnaryOp::Neg => {
                    let Ty::Int(int) = expr.ty else {
                        unreachable!("checker validated unary `-` result type")
                    };
                    let ConstValue::Int(bits) = value else {
                        unreachable!("checker validated unary `-` operand")
                    };
                    Ok(ConstValue::Int(int.normalize(bits.wrapping_neg())))
                }
                UnaryOp::Not => match value {
                    ConstValue::Bool(value) => Ok(ConstValue::Bool(!value)),
                    ConstValue::Int(bits) => {
                        let Ty::Int(int) = expr.ty else {
                            unreachable!("checker validated bitwise `!` result type")
                        };
                        Ok(ConstValue::Int(int.normalize(!bits)))
                    }
                    _ => unreachable!("checker validated unary `!` operand"),
                },
            }
        }
        ExprKind::Binary { op, lhs, rhs } => {
            if matches!(op, BinOp::And | BinOp::Or) {
                let ConstValue::Bool(left) = evaluate(lhs, context)? else {
                    unreachable!("checker validated logical operand")
                };
                let short_circuit = match op {
                    BinOp::And => !left,
                    BinOp::Or => left,
                    _ => unreachable!(),
                };
                if short_circuit {
                    return Ok(ConstValue::Bool(left));
                }
                return evaluate(rhs, context);
            }
            let left = evaluate(lhs, context)?;
            let right = evaluate(rhs, context)?;
            evaluate_binary(*op, left, right, lhs.ty, expr.span)
        }
        ExprKind::Cast { expr: inner, .. } => {
            let value = evaluate(inner, context)?;
            let bits = match value {
                ConstValue::Int(bits) => bits,
                ConstValue::Bool(value) => u64::from(value),
                _ => unreachable!("checker validated cast source"),
            };
            let Ty::Int(target) = expr.ty else {
                unreachable!("checker validated cast target")
            };
            Ok(ConstValue::Int(target.normalize(bits)))
        }
        ExprKind::StructLiteral { fields, .. } => {
            let Ty::Struct { index, .. } = expr.ty else {
                unreachable!("checker validated struct literal type")
            };
            let structure = context.types.struct_layout(index);
            let mut values = Vec::with_capacity(structure.fields.len());
            for field_layout in &structure.fields {
                let init = fields
                    .iter()
                    .find(|init| init.name == field_layout.name)
                    .expect("checker validated struct literal fields");
                values.push(evaluate(&init.value, context)?);
            }
            Ok(ConstValue::Struct(values))
        }
        ExprKind::EnumValue { variant, args, .. } => {
            let Ty::Enum { index, .. } = expr.ty else {
                unreachable!("checker validated enum value type")
            };
            let layout = context.types.enum_layout(index);
            let Some(tag) = layout.variant_index(variant) else {
                unreachable!("checker validated enum variant")
            };
            let mut fields = Vec::with_capacity(args.len());
            for argument in args {
                fields.push(evaluate(argument, context)?);
            }
            Ok(ConstValue::Enum {
                tag: tag as u32,
                fields,
            })
        }
        ExprKind::ArrayLiteral { elements } => {
            let mut values = Vec::with_capacity(elements.len());
            for element in elements {
                values.push(evaluate(element, context)?);
            }
            Ok(ConstValue::Array(values))
        }
        ExprKind::ArrayRepeat { value, count, .. } => {
            let evaluated = evaluate(value, context)?;
            let count = usize::try_from(*count)
                .map_err(|_| Diagnostic::new("array repeat count is too large", expr.span))?;
            Ok(ConstValue::Array(alloc::vec![evaluated; count]))
        }
        ExprKind::Field { base, field, .. } => {
            let value = evaluate(base, context)?;
            let Ty::Struct { index, .. } = base.ty else {
                return Err(Diagnostic::new(
                    "field access requires a struct constant",
                    expr.span,
                ));
            };
            let structure = context.types.struct_layout(index);
            let Some(position) = structure
                .fields
                .iter()
                .position(|candidate| candidate.name == *field)
            else {
                return Err(Diagnostic::new(
                    format!("struct `{}` has no field `{field}`", structure.name),
                    expr.span,
                ));
            };
            match value {
                ConstValue::Struct(values) => values.get(position).cloned().ok_or_else(|| {
                    Diagnostic::new("struct constant is missing a field", expr.span)
                }),
                _ => Err(Diagnostic::new(
                    "field access requires a struct constant",
                    expr.span,
                )),
            }
        }
        ExprKind::Index { base, index } => {
            let base_value = evaluate(base, context)?;
            let index_value = evaluate(index, context)?;
            let ConstValue::Int(index) = index_value else {
                return Err(Diagnostic::new(
                    "array index must be an integer constant",
                    expr.span,
                ));
            };
            match base_value {
                ConstValue::Array(values) => {
                    let position = usize::try_from(index).map_err(|_| {
                        Diagnostic::new(
                            "array index is out of bounds in constant expression",
                            expr.span,
                        )
                    })?;
                    values.get(position).cloned().ok_or_else(|| {
                        Diagnostic::new(
                            "array index is out of bounds in constant expression",
                            expr.span,
                        )
                    })
                }
                _ => Err(Diagnostic::new(
                    "indexing requires an array constant",
                    expr.span,
                )),
            }
        }
        ExprKind::Len { base } => {
            let value = evaluate(base, context)?;
            match value {
                ConstValue::Array(values) => Ok(ConstValue::Int(values.len() as u64)),
                ConstValue::Str(text) => Ok(ConstValue::Int(text.len() as u64)),
                _ => Err(Diagnostic::new(
                    "`.len()` is not available on this constant",
                    expr.span,
                )),
            }
        }
        ExprKind::Call { .. } => Err(Diagnostic::new(
            "function calls are not allowed in constant expressions",
            expr.span,
        )),
        ExprKind::MethodCall { .. } => Err(Diagnostic::new(
            "method calls are not allowed in constant expressions",
            expr.span,
        )),
        ExprKind::Match { .. } => Err(Diagnostic::new(
            "match expressions are not allowed in constant expressions",
            expr.span,
        )),
        ExprKind::Ref { .. } => Err(Diagnostic::new(
            "references are not allowed in constant expressions",
            expr.span,
        )),
        ExprKind::Deref { .. } => Err(Diagnostic::new(
            "dereferences are not allowed in constant expressions",
            expr.span,
        )),
        ExprKind::DynCall { .. } => Err(Diagnostic::new(
            "dynamic trait calls are not allowed in constant expressions",
            expr.span,
        )),
    }
}

fn evaluate_binary(
    op: BinOp,
    left: ConstValue,
    right: ConstValue,
    operand_ty: Ty,
    span: Span,
) -> Result<ConstValue, Diagnostic> {
    match op {
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
            let Ty::Int(int) = operand_ty else {
                unreachable!("checker validated integer operands")
            };
            let (ConstValue::Int(a), ConstValue::Int(b)) = (left, right) else {
                unreachable!("checker validated integer operands")
            };
            let result = match op {
                BinOp::Add => a.wrapping_add(b),
                BinOp::Sub => a.wrapping_sub(b),
                BinOp::Mul => a.wrapping_mul(b),
                BinOp::BitAnd => a & b,
                BinOp::BitOr => a | b,
                BinOp::BitXor => a ^ b,
                _ => unreachable!(),
            };
            Ok(ConstValue::Int(int.normalize(result)))
        }
        BinOp::Div | BinOp::Rem => {
            let Ty::Int(int) = operand_ty else {
                unreachable!("checker validated integer operands")
            };
            let (ConstValue::Int(a), ConstValue::Int(b)) = (left, right) else {
                unreachable!("checker validated integer operands")
            };
            if b == 0 {
                return Err(Diagnostic::new(
                    "division by zero in constant expression",
                    span,
                ));
            }
            let result = if int.is_signed() {
                let (a, b) = (a as i64, b as i64);
                if a == i64::MIN && b == -1 {
                    return Err(Diagnostic::new(
                        "division overflow in constant expression",
                        span,
                    ));
                }
                (if op == BinOp::Div { a / b } else { a % b }) as u64
            } else if op == BinOp::Div {
                a / b
            } else {
                a % b
            };
            Ok(ConstValue::Int(int.normalize(result)))
        }
        BinOp::Shl | BinOp::Shr => {
            let Ty::Int(int) = operand_ty else {
                unreachable!("checker validated integer operands")
            };
            let (ConstValue::Int(a), ConstValue::Int(b)) = (left, right) else {
                unreachable!("checker validated integer operands")
            };
            let count = (b as u32) & int.shift_mask();
            let result = if op == BinOp::Shl {
                a << count
            } else if int.is_signed() {
                ((a as i64) >> count) as u64
            } else {
                a >> count
            };
            Ok(ConstValue::Int(int.normalize(result)))
        }
        BinOp::Eq | BinOp::Ne => match (left, right) {
            (ConstValue::Bool(a), ConstValue::Bool(b)) => Ok(ConstValue::Bool(match op {
                BinOp::Eq => a == b,
                BinOp::Ne => a != b,
                _ => unreachable!(),
            })),
            (ConstValue::Int(a), ConstValue::Int(b)) => {
                let Ty::Int(int) = operand_ty else {
                    unreachable!("checker validated integer operands")
                };
                let equal = if int.is_signed() {
                    (a as i64) == (b as i64)
                } else {
                    a == b
                };
                Ok(ConstValue::Bool(match op {
                    BinOp::Eq => equal,
                    BinOp::Ne => !equal,
                    _ => unreachable!(),
                }))
            }
            _ => unreachable!("checker validated comparison operands"),
        },
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            let (ConstValue::Int(a), ConstValue::Int(b)) = (left, right) else {
                unreachable!("checker validated integer operands")
            };
            let Ty::Int(int) = operand_ty else {
                unreachable!("checker validated integer operands")
            };
            let ordering = if int.is_signed() {
                (a as i64).cmp(&(b as i64))
            } else {
                a.cmp(&b)
            };
            let result = match op {
                BinOp::Lt => ordering.is_lt(),
                BinOp::Le => ordering.is_le(),
                BinOp::Gt => ordering.is_gt(),
                BinOp::Ge => ordering.is_ge(),
                _ => unreachable!(),
            };
            Ok(ConstValue::Bool(result))
        }
        BinOp::And | BinOp::Or => unreachable!("handled before operand evaluation"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::analyze;
    use crate::parser::parse_source;

    fn eval_item(source: &str) -> ConstValue {
        let mut program = parse_source(source).expect("parses");
        let analysis = analyze(&mut program).expect("checks");
        let name = analysis.item_order.last().expect("an item");
        analysis.items[name].value.clone()
    }

    #[test]
    fn evaluates_arithmetic_with_type_width() {
        assert_eq!(
            eval_item("const X: u8 = 250 + 10; fn main() {}"),
            ConstValue::Int(4)
        );
        assert_eq!(
            eval_item("const X: i8 = -128; fn main() {}"),
            ConstValue::Int(0xffff_ffff_ffff_ff80)
        );
    }

    #[test]
    fn evaluates_signed_and_unsigned_division() {
        assert_eq!(
            eval_item("const X: i64 = -7 / 2; fn main() {}"),
            ConstValue::Int((-3i64) as u64)
        );
        assert_eq!(
            eval_item("const X: i64 = -7 % 2; fn main() {}"),
            ConstValue::Int((-1i64) as u64)
        );
        assert_eq!(
            eval_item("const X: u32 = 0xffff_ffff / 2; fn main() {}"),
            ConstValue::Int(0x7fff_ffff)
        );
    }

    #[test]
    fn evaluates_shifts_with_masked_count() {
        assert_eq!(
            eval_item("const X: u8 = 1 << 8; fn main() {}"),
            ConstValue::Int(1)
        );
        assert_eq!(
            eval_item("const X: i8 = -8 >> 1; fn main() {}"),
            ConstValue::Int((-4i8) as u64)
        );
        assert_eq!(
            eval_item("const X: u8 = 0xff >> 1; fn main() {}"),
            ConstValue::Int(0x7f)
        );
    }

    #[test]
    fn evaluates_comparisons_by_signedness() {
        let mut program = parse_source(
            "const BIG: u32 = 0xffff_ffff; const FLAG: bool = BIG > 0; const NEG: i32 = -1; const SIGNED: bool = NEG < 0; fn main() {}",
        )
        .expect("parses");
        let analysis = analyze(&mut program).expect("checks");
        assert_eq!(analysis.items["FLAG"].value, ConstValue::Bool(true));
        assert_eq!(analysis.items["SIGNED"].value, ConstValue::Bool(true));
    }

    #[test]
    fn evaluates_unsigned_compare_and_const_references() {
        let mut program = parse_source(
            "const BIG: u32 = 0xffff_ffff; const FLAG: bool = BIG > 0; const NUM: i64 = 3; const SUM: i64 = NUM + 4; fn main() {}",
        )
        .expect("parses");
        let analysis = analyze(&mut program).expect("checks");
        assert_eq!(analysis.items["BIG"].value, ConstValue::Int(0xffff_ffff));
        assert_eq!(analysis.items["FLAG"].value, ConstValue::Bool(true));
        assert_eq!(analysis.items["SUM"].value, ConstValue::Int(7));
    }

    #[test]
    fn evaluates_casts() {
        assert_eq!(
            eval_item("const NEG: i8 = -1; const X: u64 = NEG as u64; fn main() {}"),
            ConstValue::Int(u64::MAX)
        );
        assert_eq!(
            eval_item("const X: u8 = 0x1ff as u8; fn main() {}"),
            ConstValue::Int(0xff)
        );
        assert_eq!(
            eval_item("const X: i64 = true as i64; fn main() {}"),
            ConstValue::Int(1)
        );
    }

    #[test]
    fn evaluates_bool_equality() {
        assert_eq!(
            eval_item("const X: bool = true == false; fn main() {}"),
            ConstValue::Bool(false)
        );
        assert_eq!(
            eval_item("const X: bool = true != false; fn main() {}"),
            ConstValue::Bool(true)
        );
        assert_eq!(
            eval_item("const X: bool = !(1 == 1); fn main() {}"),
            ConstValue::Bool(false)
        );
    }

    #[test]
    fn evaluates_struct_enum_and_array_constants() {
        assert_eq!(
            eval_item("struct Point { x: i64, y: i64 } const P: Point = Point { x: 1, y: 2 }; fn main() {}"),
            ConstValue::Struct(alloc::vec![ConstValue::Int(1), ConstValue::Int(2)])
        );
        assert_eq!(
            eval_item(
                "enum Status { Idle, Busy(i64) } const S: Status = Status::Busy(7); fn main() {}"
            ),
            ConstValue::Enum {
                tag: 1,
                fields: alloc::vec![ConstValue::Int(7)]
            }
        );
        assert_eq!(
            eval_item("const A: [i64; 3] = [4, 5, 6]; fn main() {}"),
            ConstValue::Array(alloc::vec![
                ConstValue::Int(4),
                ConstValue::Int(5),
                ConstValue::Int(6)
            ])
        );
        assert_eq!(
            eval_item("const A: [i64; 3] = [7; 3]; fn main() {}"),
            ConstValue::Array(alloc::vec![
                ConstValue::Int(7),
                ConstValue::Int(7),
                ConstValue::Int(7)
            ])
        );
    }

    #[test]
    fn evaluates_field_index_and_len_on_constants() {
        assert_eq!(
            eval_item("struct Point { x: i64, y: i64 } const P: Point = Point { x: 3, y: 4 }; const X: i64 = P.x + P.y; fn main() {}"),
            ConstValue::Int(7)
        );
        assert_eq!(
            eval_item("const A: [i64; 3] = [4, 5, 6]; const X: i64 = A[1]; fn main() {}"),
            ConstValue::Int(5)
        );
        assert_eq!(
            eval_item("const A: [i64; 3] = [4, 5, 6]; const X: usize = A.len(); fn main() {}"),
            ConstValue::Int(3)
        );
        assert_eq!(
            eval_item("const X: usize = \"hello\".len(); fn main() {}"),
            ConstValue::Int(5)
        );
    }

    #[test]
    fn rejects_division_by_zero() {
        let mut program = parse_source("const X: i64 = 1 / 0; fn main() {}").unwrap();
        let error = analyze(&mut program).err().expect("division by zero fails");
        assert!(error.message.contains("division by zero"));
    }

    #[test]
    fn rejects_mutable_static_in_initializer() {
        let mut program =
            parse_source("static mut X: i64 = 1; const Y: i64 = X; fn main() {}").unwrap();
        let error = analyze(&mut program)
            .err()
            .expect("mutable static reference fails");
        assert!(error.message.contains("mutable static"));
    }

    #[test]
    fn rejects_function_calls_in_initializer() {
        let mut program =
            parse_source("fn f() -> i64 { return 1; } const X: i64 = f(); fn main() {}").unwrap();
        let error = analyze(&mut program).err().expect("call in const fails");
        assert!(error
            .message
            .contains("not allowed in constant expressions"));
    }

    #[test]
    fn rejects_match_in_initializer() {
        let mut program = parse_source("const X: i64 = match 1 { _ => 2 }; fn main() {}").unwrap();
        let error = analyze(&mut program).err().expect("match in const fails");
        assert!(error
            .message
            .contains("match expressions are not allowed in constant expressions"));
    }
}
