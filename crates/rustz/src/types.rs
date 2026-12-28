//! Value types, function signatures, and constant values shared by the
//! checker, constant evaluator, and code generator.
//!
//! Integer values are represented in a canonical 64-bit form at runtime:
//! unsigned types are zero-extended, signed types are sign-extended from their
//! width. Every integer operation produces a canonical result, so comparisons,
//! division, and shifts only need the operation's width and signedness.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

/// Maximum argument words passed in registers by the rustz calling
/// convention (`RDI`, `RSI`, `RDX`, `RCX`, `R8`, `R9`).
pub const MAX_ARGUMENT_WORDS: usize = 6;

/// Maximum words a value can return in registers (`RAX`, `RDX`, `RCX`, `RSI`,
/// `R8`, `R9`). Aggregate values (structs, enums, arrays) are bounded by this
/// so they can be ordinary expression results, parameters, and returns.
pub const MAX_RETURN_WORDS: usize = 6;

/// A fixed-width integer type.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum IntType {
    I8,
    I16,
    I32,
    I64,
    Isize,
    U8,
    U16,
    U32,
    U64,
    Usize,
}

impl IntType {
    /// Width in bits on x86-64 (`isize`/`usize` are 64-bit).
    pub const fn bits(self) -> u32 {
        match self {
            IntType::I8 | IntType::U8 => 8,
            IntType::I16 | IntType::U16 => 16,
            IntType::I32 | IntType::U32 => 32,
            IntType::I64 | IntType::Isize | IntType::U64 | IntType::Usize => 64,
        }
    }

    pub const fn is_signed(self) -> bool {
        matches!(
            self,
            IntType::I8 | IntType::I16 | IntType::I32 | IntType::I64 | IntType::Isize
        )
    }

    pub const fn name(self) -> &'static str {
        match self {
            IntType::I8 => "i8",
            IntType::I16 => "i16",
            IntType::I32 => "i32",
            IntType::I64 => "i64",
            IntType::Isize => "isize",
            IntType::U8 => "u8",
            IntType::U16 => "u16",
            IntType::U32 => "u32",
            IntType::U64 => "u64",
            IntType::Usize => "usize",
        }
    }

    /// Whether a written literal `value` (or `-value` when `negated`) can be
    /// represented in this type.
    pub const fn fits_literal(self, value: u64, negated: bool) -> bool {
        let bits = self.bits();
        if self.is_signed() {
            let limit: u128 = 1u128 << (bits - 1);
            if negated {
                (value as u128) <= limit
            } else {
                (value as u128) < limit
            }
        } else if negated {
            false
        } else {
            (value as u128) < (1u128 << bits)
        }
    }

    /// Bit mask of the value's width.
    pub const fn mask(self) -> u64 {
        let bits = self.bits();
        if bits == 64 {
            u64::MAX
        } else {
            (1u64 << bits) - 1
        }
    }

    /// Mask applied to a shift count (matches Rust's wrapping shift amount).
    pub const fn shift_mask(self) -> u32 {
        self.bits() - 1
    }

    /// Reduces an arbitrary bit pattern to this type's canonical 64-bit form:
    /// zero-extended when unsigned, sign-extended when signed.
    pub const fn normalize(self, value: u64) -> u64 {
        let bits = self.bits();
        if bits == 64 {
            value
        } else if self.is_signed() {
            let shift = 64 - bits;
            (((value << shift) as i64) >> shift) as u64
        } else {
            value & self.mask()
        }
    }
}

/// Lifetime region attached to reference and slice types. Regions make
/// lifetime checking type-directed: two `&'a i64` and `&'b i64` are different
/// types, `&'static` coerces to any shared region, and `Infer` marks an
/// elided region in a `let` annotation that adopts the initializer's region.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Region {
    /// `'static`, or a borrow of a static item.
    Static,
    /// A borrow of a local's storage. All locals in a function share this
    /// approximation: locals never outlive the frame, so their borrows are
    /// mutually compatible but cannot escape through a return.
    Local,
    /// A bound lifetime — a declared `'a` or an elided input region —
    /// interned to a unique id. Equality is by id.
    Named(u32),
    /// An elided region in a `let` annotation; unifies with the
    /// initializer's region.
    Infer,
    /// A borrow of a temporary (rvalue materialization).
    Temp,
}

/// A rustz value type.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Ty {
    /// The empty value, written `()`.
    Unit,
    Bool,
    Int(IntType),
    /// A fat pointer to bytes: pointer plus length, two 64-bit words.
    Str,
    /// The type of an expression that never produces a value (written `!`).
    Never,
    /// A user-defined struct: index into the checked struct table plus the
    /// total number of 64-bit words the value occupies.
    Struct {
        index: u32,
        words: usize,
    },
    /// A user-defined enum: index into the checked enum table plus the total
    /// number of 64-bit words (tag + largest payload).
    Enum {
        index: u32,
        words: usize,
    },
    /// A fixed-size array: index into the element-type table, element count,
    /// and total word count (`length * element words`).
    Array {
        element: u32,
        length: u32,
        words: usize,
    },
    /// A one-word pointer to a value: index of the pointee type in the type
    /// table, the pointee's word count, whether the reference is mutable, and
    /// its lifetime region.
    Ref {
        inner: u32,
        inner_words: usize,
        mutable: bool,
        region: Region,
    },
    /// A two-word fat pointer `(data pointer, length)` to a contiguous
    /// sequence: index of the element type in the type table, the element's
    /// word count, whether elements may be written through it, and its
    /// lifetime region.
    Slice {
        element: u32,
        element_words: usize,
        mutable: bool,
        region: Region,
    },
    /// A two-word fat pointer `(data pointer, vtable pointer)` to a trait
    /// object: index into the trait table, whether mutable access is
    /// allowed, and its lifetime region (the `&'a`/`&'a mut` in front of
    /// `dyn Trait`).
    Dyn {
        trait_index: u32,
        mutable: bool,
        region: Region,
    },
}

impl Ty {
    pub const I64: Ty = Ty::Int(IntType::I64);

    pub fn name(self) -> &'static str {
        match self {
            Ty::Unit => "()",
            Ty::Bool => "bool",
            Ty::Int(int) => int.name(),
            Ty::Str => "str",
            Ty::Never => "!",
            Ty::Struct { .. } => "struct",
            Ty::Enum { .. } => "enum",
            Ty::Array { .. } => "array",
            Ty::Ref { .. } => "reference",
            Ty::Slice { .. } => "slice",
            Ty::Dyn { .. } => "dyn trait",
        }
    }

    /// True when the type is a borrow (reference, slice, or trait object)
    /// that cannot be stored in aggregates or items. Returns are allowed
    /// under region checking.
    pub const fn is_borrow(self) -> bool {
        matches!(self, Ty::Ref { .. } | Ty::Slice { .. } | Ty::Dyn { .. })
    }

    pub const fn is_int(self) -> bool {
        matches!(self, Ty::Int(_))
    }

    /// Number of 64-bit words a value of this type occupies.
    pub fn words(self) -> usize {
        match self {
            Ty::Unit => 0,
            Ty::Str => 2,
            Ty::Bool | Ty::Int(_) | Ty::Never => 1,
            Ty::Struct { words, .. } | Ty::Enum { words, .. } | Ty::Array { words, .. } => words,
            Ty::Ref { .. } => 1,
            Ty::Slice { .. } => 2,
            Ty::Dyn { .. } => 2,
        }
    }

    /// Resolves one of the built-in primitive type names.
    pub fn from_primitive_name(name: &str) -> Option<Ty> {
        let parsed = match name {
            "i8" => Ty::Int(IntType::I8),
            "i16" => Ty::Int(IntType::I16),
            "i32" => Ty::Int(IntType::I32),
            "i64" => Ty::Int(IntType::I64),
            "isize" => Ty::Int(IntType::Isize),
            "u8" => Ty::Int(IntType::U8),
            "u16" => Ty::Int(IntType::U16),
            "u32" => Ty::Int(IntType::U32),
            "u64" => Ty::Int(IntType::U64),
            "usize" => Ty::Int(IntType::Usize),
            "bool" => Ty::Bool,
            "str" => Ty::Str,
            "()" => Ty::Unit,
            "!" => Ty::Never,
            _ => return None,
        };
        Some(parsed)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FnSig {
    pub params: Vec<Ty>,
    pub ret: Ty,
    /// Lifetime parameters declared on the function, mapping each `'name` to
    /// its interned [`Region::Named`] id. Used to resolve `'a` annotations in
    /// the body and to validate that every declared lifetime is used.
    pub lifetimes: BTreeMap<String, u32>,
}

impl FnSig {
    pub fn argument_words(&self) -> usize {
        self.params.iter().map(|ty| ty.words()).sum()
    }
}

/// A compile-time value of a `const` or `static` initializer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConstValue {
    /// Canonical 64-bit bits of the integer type.
    Int(u64),
    Bool(bool),
    Str(String),
    /// Struct fields in declaration order.
    Struct(Vec<ConstValue>),
    /// Enum variant tag and payload fields in declaration order.
    Enum {
        tag: u32,
        fields: Vec<ConstValue>,
    },
    /// Array elements in order.
    Array(Vec<ConstValue>),
}

/// Kind of top-level item.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ItemKind {
    Const,
    Static,
    StaticMut,
}

/// A checked `const` or `static` item.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ItemInfo {
    pub kind: ItemKind,
    pub ty: Ty,
    pub value: ConstValue,
}

/// One resolved struct field: name, visibility, type, and 64-bit word offset
/// inside the struct value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StructField {
    pub name: String,
    pub public: bool,
    pub ty: Ty,
    pub word_offset: usize,
}

/// A resolved struct layout in declaration order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StructLayout {
    /// Concrete canonical name (`Name`, `module::Name`, or `Name<...>` for a
    /// monomorphized generic instance).
    pub name: String,
    /// Module that declares the struct (controls private field visibility).
    pub module: String,
    /// Canonical template path when this is a monomorphized generic instance.
    pub template: Option<String>,
    /// Concrete type arguments for a monomorphized generic instance.
    pub type_arguments: Vec<Ty>,
    pub fields: Vec<StructField>,
    pub total_words: usize,
}

impl StructLayout {
    pub fn field(&self, name: &str) -> Option<&StructField> {
        self.fields.iter().find(|field| field.name == name)
    }
}

/// One resolved enum variant. Word 0 of an enum value is the variant tag;
/// payload fields start at word 1 in declaration order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnumVariant {
    pub name: String,
    pub fields: Vec<Ty>,
    pub field_offsets: Vec<usize>,
}

/// A resolved enum layout in declaration order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnumLayout {
    /// Concrete canonical name (`Name`, `module::Name`, or `Name<...>` for a
    /// monomorphized generic instance).
    pub name: String,
    /// Canonical template path when this is a monomorphized generic instance.
    pub template: Option<String>,
    /// Concrete type arguments for a monomorphized generic instance.
    pub type_arguments: Vec<Ty>,
    pub variants: Vec<EnumVariant>,
    pub max_payload_words: usize,
}

impl EnumLayout {
    /// Total words of any value of this enum: one tag word plus the largest
    /// variant payload.
    pub fn total_words(&self) -> usize {
        1 + self.max_payload_words
    }

    pub fn variant_index(&self, name: &str) -> Option<usize> {
        self.variants
            .iter()
            .position(|variant| variant.name == name)
    }
}

/// Signatures of the compiler builtins. They are always in scope and cannot be
/// redefined by user code. `__write` and `__write_byte` front Rustix syscall
/// 2 (`write`); `__exit` fronts syscall 1; `__syscall6` reaches the raw
/// `int 0x80` ABI (number in `RAX`, arguments in `RDI`, `RSI`, `RDX`, `R10`,
/// `R8`, `R9`). `__format` is variadic and handled specially by the checker
/// and code generator, so it has no fixed signature here.
pub fn builtin_signature(name: &str) -> Option<FnSig> {
    let signature = match name {
        "__write" => FnSig {
            params: alloc::vec![Ty::I64, Ty::Str],
            ret: Ty::I64,
            lifetimes: BTreeMap::new(),
        },
        "__write_byte" => FnSig {
            params: alloc::vec![Ty::I64, Ty::I64],
            ret: Ty::I64,
            lifetimes: BTreeMap::new(),
        },
        "__exit" => FnSig {
            params: alloc::vec![Ty::I64],
            ret: Ty::Never,
            lifetimes: BTreeMap::new(),
        },
        "__syscall6" => FnSig {
            params: alloc::vec![Ty::I64; 7],
            ret: Ty::I64,
            lifetimes: BTreeMap::new(),
        },
        _ => return None,
    };
    Some(signature)
}

/// True for every reserved compiler-builtin name, including the variadic
/// `__format` which has no fixed signature.
pub fn is_builtin_name(name: &str) -> bool {
    name == "__format" || builtin_signature(name).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_widths_and_signedness() {
        assert_eq!(IntType::I8.bits(), 8);
        assert!(IntType::I8.is_signed());
        assert_eq!(IntType::Usize.bits(), 64);
        assert!(!IntType::U64.is_signed());
        assert_eq!(IntType::I32.shift_mask(), 31);
        assert_eq!(IntType::U64.shift_mask(), 63);
    }

    #[test]
    fn literal_fits_follows_signed_and_unsigned_ranges() {
        assert!(IntType::I8.fits_literal(127, false));
        assert!(!IntType::I8.fits_literal(128, false));
        assert!(IntType::I8.fits_literal(128, true));
        assert!(!IntType::I8.fits_literal(129, true));
        assert!(!IntType::U8.fits_literal(1, true));
        assert!(IntType::U8.fits_literal(255, false));
        assert!(!IntType::U8.fits_literal(256, false));
        assert!(IntType::U64.fits_literal(u64::MAX, false));
        assert!(!IntType::I64.fits_literal(u64::MAX, false));
    }

    #[test]
    fn normalize_sign_extends_signed_and_zero_extends_unsigned() {
        assert_eq!(IntType::I8.normalize(0xff), u64::MAX);
        assert_eq!(IntType::I8.normalize(0x7f), 0x7f);
        assert_eq!(IntType::U8.normalize(0x1ff), 0xff);
        assert_eq!(IntType::I32.normalize(0xffff_ffff), u64::MAX);
        assert_eq!(IntType::U32.normalize(0x1_ffff_ffff), 0xffff_ffff);
        assert_eq!(IntType::I64.normalize(u64::MAX), u64::MAX);
        assert_eq!(IntType::U64.normalize(u64::MAX), u64::MAX);
    }
}
