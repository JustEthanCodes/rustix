//! Syntax tree for the rustz language subset.
//!
//! The parser fills the tree with spans and placeholder types; the checker in
//! `check` validates it and writes the resolved [`Ty`] into every expression's
//! `ty` field before `codegen` consumes it.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::diag::Span;
use crate::types::{ItemKind, Ty};

/// Joins a module path and a declaration name into a canonical key:
/// `name` in the crate root, `module::name` otherwise.
pub fn qualified_name(module: &str, name: &str) -> String {
    if module.is_empty() {
        String::from(name)
    } else {
        format!("{module}::{name}")
    }
}

/// One trait bound written on a type parameter, e.g. `T: Score`.
#[derive(Clone)]
pub struct Bound {
    pub path: String,
    pub span: Span,
}

/// A generic type parameter with optional trait bounds.
#[derive(Clone)]
pub struct TypeParam {
    pub name: String,
    pub bounds: Vec<Bound>,
}

/// Method receiver style.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Receiver {
    /// `self` (by value)
    Value,
    /// `&self`
    Shared,
    /// `&mut self`
    Mutable,
}

/// One method signature in a trait definition.
#[derive(Clone)]
pub struct TraitMethodSig {
    pub name: String,
    pub name_span: Span,
    /// Lifetime parameters declared on the method (`fn m<'a>(...)`).
    /// Type parameters on methods remain unsupported.
    pub lifetime_params: Vec<String>,
    /// `None` for an associated function without a `self` receiver.
    pub receiver: Option<Receiver>,
    pub params: Vec<Param>,
    pub ret: Option<TypeExpr>,
    /// Optional default body (`fn m(...) { ... }` instead of `;`).
    pub default_body: Option<Block>,
}

/// A `trait Name { fn ...; }` definition.
#[derive(Clone)]
pub struct TraitDef {
    pub module: String,
    pub public: bool,
    pub name: String,
    pub name_span: Span,
    pub methods: Vec<TraitMethodSig>,
}

/// One method in an `impl` block.
#[derive(Clone)]
pub struct ImplMethod {
    pub name: String,
    pub name_span: Span,
    /// Lifetime parameters declared on the method (`fn m<'a>(...)`).
    pub lifetime_params: Vec<String>,
    /// `None` for an associated function without a `self` receiver.
    pub receiver: Option<Receiver>,
    pub params: Vec<Param>,
    pub ret: Option<TypeExpr>,
    pub body: Block,
}

/// An `impl Trait for Type { ... }` or `impl Type { ... }` block.
#[derive(Clone)]
pub struct ImplBlock {
    pub module: String,
    pub type_params: Vec<TypeParam>,
    pub trait_name: Option<String>,
    pub trait_span: Span,
    pub target: TypeExpr,
    pub target_span: Span,
    pub methods: Vec<ImplMethod>,
}

/// One parsed source file: struct/enum definitions, top-level items
/// (`const`/`static`), functions, modules, traits, impls, and `use`
/// declarations.
pub struct Program {
    pub structs: Vec<StructDef>,
    pub enums: Vec<EnumDef>,
    pub traits: Vec<TraitDef>,
    pub impls: Vec<ImplBlock>,
    pub items: Vec<Item>,
    pub functions: Vec<FnDef>,
    /// Inline modules declared in the file (root is implicit).
    pub modules: Vec<ModuleDecl>,
    /// `use` declarations (resolved by the checker).
    pub uses: Vec<UseDecl>,
    /// Names of declarations provided by the compiler prelude (always in
    /// unqualified scope from any module).
    pub prelude_types: Vec<String>,
    pub prelude_values: Vec<String>,
}

/// A top-level `mod name { ... }` or `mod name;` declaration.
#[derive(Clone)]
pub struct ModuleDecl {
    /// Canonical module path, e.g. `alpha` or `alpha::beta`.
    pub path: String,
    pub public: bool,
    /// True for a file module (`mod name;`), whose body is loaded from
    /// `<base>/<path segments>.rs` by the driver.
    pub external: bool,
    pub span: Span,
}

/// A `use path;` or `use path as alias;` declaration.
pub struct UseDecl {
    /// Module containing the `use` declaration ("" for the crate root).
    pub module: String,
    /// Path as written, e.g. `crate::alpha::Point` or `Option::Some`.
    pub path: String,
    /// Name bound in the containing module.
    pub alias: String,
    pub span: Span,
}

/// An `enum Name { Variant, Variant(Type, ...), ... }` definition.
#[derive(Clone)]
pub struct EnumDef {
    pub module: String,
    pub public: bool,
    /// Lifetime parameters declared on the enum (`enum E<'a>`).
    pub lifetime_params: Vec<String>,
    pub type_params: Vec<TypeParam>,
    pub name: String,
    pub name_span: Span,
    pub variants: Vec<VariantDef>,
}

#[derive(Clone)]
pub struct VariantDef {
    pub name: String,
    pub name_span: Span,
    pub fields: Vec<TypeExpr>,
}

/// A `struct Name { field: Type, ... }` definition.
#[derive(Clone)]
pub struct StructDef {
    pub module: String,
    pub public: bool,
    /// Lifetime parameters declared on the struct (`struct S<'a>`).
    pub lifetime_params: Vec<String>,
    pub type_params: Vec<TypeParam>,
    pub name: String,
    pub name_span: Span,
    pub fields: Vec<FieldDef>,
}

#[derive(Clone)]
pub struct FieldDef {
    pub name: String,
    pub name_span: Span,
    pub public: bool,
    pub ty: TypeExpr,
}

/// One `field: value` entry in a struct literal.
#[derive(Clone)]
pub struct FieldInit {
    pub name: String,
    pub name_span: Span,
    pub value: Expr,
}

/// A top-level `const`, `static`, or `static mut` item.
pub struct Item {
    pub kind: ItemKind,
    pub module: String,
    pub public: bool,
    pub name: String,
    pub name_span: Span,
    pub ty: TypeExpr,
    pub init: Expr,
}

#[derive(Clone)]
pub struct FnDef {
    pub module: String,
    pub public: bool,
    pub type_params: Vec<TypeParam>,
    /// Declared lifetime parameters (`<'a, 'b>`), in order. Distinct from
    /// `type_params`; rustz only supports lifetimes on functions.
    pub lifetime_params: Vec<String>,
    pub name: String,
    pub name_span: Span,
    pub params: Vec<Param>,
    pub ret: Option<TypeExpr>,
    pub body: Block,
}

#[derive(Clone)]
pub struct Param {
    pub name: String,
    pub name_span: Span,
    pub ty: TypeExpr,
}

/// A written type: a name (`i64`, `Point`, `()`, `!`) or a fixed-size array
/// `[Element; N]`.
#[derive(Clone)]
pub struct TypeExpr {
    pub kind: TypeExprKind,
    pub span: Span,
}

#[derive(Clone)]
pub enum TypeExprKind {
    Named(String),
    /// `Path<'a, Arg1, Arg2>` in a type position: leading lifetime arguments
    /// and type arguments, kept separate.
    Generic {
        path: String,
        lifetimes: Vec<String>,
        arguments: Vec<TypeExpr>,
    },
    Array {
        element: Box<TypeExpr>,
        length: u64,
    },
    /// `&'a T` or `&mut T`; `lifetime` is `None` when elided.
    Ref {
        mutable: bool,
        lifetime: Option<String>,
        inner: Box<TypeExpr>,
    },
    /// `&'a [T]` or `&mut [T]`; `lifetime` is `None` when elided.
    Slice {
        mutable: bool,
        lifetime: Option<String>,
        element: Box<TypeExpr>,
    },
    /// `&'a dyn Trait` or `&'a mut dyn Trait`; `lifetime` is `None` when
    /// elided.
    DynRef {
        mutable: bool,
        lifetime: Option<String>,
        path: String,
    },
}

impl TypeExpr {
    pub fn named(name: &str, span: Span) -> Self {
        Self {
            kind: TypeExprKind::Named(String::from(name)),
            span,
        }
    }

    /// True when this type expression mentions the `Self` type name.
    pub fn mentions_self(&self) -> bool {
        match &self.kind {
            TypeExprKind::Named(name) => name == "Self",
            TypeExprKind::Generic { arguments, .. } => {
                arguments.iter().any(|argument| argument.mentions_self())
            }
            TypeExprKind::Array { element, .. } | TypeExprKind::Slice { element, .. } => {
                element.mentions_self()
            }
            TypeExprKind::Ref { inner, .. } => inner.mentions_self(),
            TypeExprKind::DynRef { .. } => false,
        }
    }
}

#[derive(Clone)]
pub struct Block {
    pub statements: Vec<Stmt>,
    pub span: Span,
}

#[derive(Clone)]
pub enum Stmt {
    Let {
        name: String,
        name_span: Span,
        mutable: bool,
        ty: Option<TypeExpr>,
        init: Expr,
    },
    Assign {
        target: Expr,
        value: Expr,
    },
    If {
        condition: Expr,
        then_block: Block,
        else_block: Option<Block>,
    },
    IfLet {
        pattern: Pattern,
        scrutinee: Expr,
        then_block: Block,
        else_block: Option<Block>,
    },
    While {
        condition: Expr,
        body: Block,
    },
    WhileLet {
        pattern: Pattern,
        scrutinee: Expr,
        body: Block,
    },
    For {
        name: String,
        start: Expr,
        end: Expr,
        inclusive: bool,
        body: Block,
    },
    Loop {
        body: Block,
    },
    Break {
        span: Span,
    },
    Continue {
        span: Span,
    },
    Return {
        value: Option<Expr>,
        span: Span,
    },
    Expr {
        expr: Expr,
    },
}

#[derive(Clone)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
    /// Set by the checker for every expression.
    pub ty: Ty,
}

impl Expr {
    pub fn new(kind: ExprKind, span: Span) -> Self {
        Self {
            kind,
            span,
            ty: Ty::Unit,
        }
    }
}

#[derive(Clone)]
pub enum ExprKind {
    Int(u64),
    Bool(bool),
    Str(String),
    Var(String),
    Call {
        callee: String,
        args: Vec<Expr>,
    },
    Unary {
        op: UnaryOp,
        operand: Box<Expr>,
    },
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Cast {
        expr: Box<Expr>,
        target: TypeExpr,
    },
    Field {
        base: Box<Expr>,
        field: String,
        field_span: Span,
    },
    StructLiteral {
        name: String,
        name_span: Span,
        fields: Vec<FieldInit>,
    },
    /// `EnumName::Variant` or `EnumName::Variant(arg, ...)`.
    EnumValue {
        enum_name: String,
        enum_span: Span,
        variant: String,
        variant_span: Span,
        args: Vec<Expr>,
    },
    /// `match scrutinee { pattern => body, ... }`.
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    /// `[e1, e2, ...]`
    ArrayLiteral {
        elements: Vec<Expr>,
    },
    /// `[value; N]`
    ArrayRepeat {
        value: Box<Expr>,
        count: u64,
        count_span: Span,
    },
    /// `base[index]`
    Index {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    /// `&expr` or `&mut expr`.
    Ref {
        mutable: bool,
        expr: Box<Expr>,
    },
    /// `*expr` (dereference a reference).
    Deref {
        expr: Box<Expr>,
    },
    /// `base.len()` on arrays, slices, and `str` (rewritten from a method
    /// call by the checker).
    Len {
        base: Box<Expr>,
    },
    /// `receiver.method(args...)`; the checker resolves it to a trait/inherent
    /// method call or the built-in `.len()`.
    MethodCall {
        receiver: Box<Expr>,
        method: String,
        method_span: Span,
        args: Vec<Expr>,
    },
    /// Dynamic dispatch through a trait-object vtable. Produced by the
    /// checker from a method call on `&dyn Trait` / `&mut dyn Trait`.
    DynCall {
        receiver: Box<Expr>,
        method_index: u32,
        args: Vec<Expr>,
    },
}

/// One arm of a `match` expression.
#[derive(Clone)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub body: MatchBody,
}

/// Arm body: a single expression (whose value is the arm's value) or a block
/// (always `()`).
#[derive(Clone)]
pub enum MatchBody {
    Expr(Expr),
    Block(Block),
}

/// A `match` pattern. Patterns nest recursively (for example
/// `Outer::Wrap(Inner::Value(v))` or `Shape::Dot(Point { x, y })`).
#[derive(Clone)]
pub enum Pattern {
    /// `_`
    Wildcard,
    /// A bare identifier: matches any value and binds it immutably.
    Binding { name: String, span: Span },
    /// `EnumName::Variant` or `EnumName::Variant(pattern, ...)`.
    Enum {
        enum_name: String,
        enum_span: Span,
        variant: String,
        variant_span: Span,
        args: Vec<Pattern>,
        span: Span,
    },
    /// `StructName { field, field: pattern, ... }`; omitted fields are ignored.
    Struct {
        name: String,
        name_span: Span,
        fields: Vec<StructPatternField>,
        span: Span,
    },
    /// An integer literal pattern (optionally negated).
    Int {
        value: u64,
        negated: bool,
        span: Span,
    },
    /// `true` or `false`.
    Bool { value: bool, span: Span },
    /// `[pattern, pattern, ...]` matching a fixed-size array element-wise.
    Array { elements: Vec<Pattern>, span: Span },
}

/// One field pattern inside a struct pattern.
#[derive(Clone)]
pub struct StructPatternField {
    pub name: String,
    pub name_span: Span,
    pub pattern: Pattern,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnaryOp {
    /// Arithmetic negation (`-x`), signed integers only.
    Neg,
    /// Logical negation on `bool`, bitwise complement on integers.
    Not,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}
