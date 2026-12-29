//! Type checking and semantic validation for the rustz language subset.
//!
//! `analyze` validates a parsed [`Program`](crate::ast::Program), writes the
//! resolved type of every expression into its `ty` field, evaluates top-level
//! `const`/`static` items, and returns an [`Analysis`] with the facts the code
//! generator needs. It enforces the subset's rules:
//!
//! - one value namespace for functions and items; compiler builtins and
//!   `_start` are reserved;
//! - `main` is the entry point, takes no parameters, and returns `()`, `i64`,
//!   or `!`;
//! - integer literals adapt to the expected integer type (default `i64`) and
//!   must fit that type;
//! - locals are immutable unless declared `let mut`; `static mut` items are the
//!   only mutable globals;
//! - `break`/`continue` only appear inside loops;
//! - every function with a non-`()` return type must return or diverge on all
//!   paths;
//! - at most six argument words per function definition (the rustz calling
//!   convention passes them in registers).

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::ast::{
    qualified_name, BinOp, Block, EnumDef, Expr, ExprKind, FieldInit, FnDef, ImplBlock, ImplMethod,
    Item, MatchArm, MatchBody, Param, Pattern, Program, Receiver, Stmt, StructDef, TraitDef,
    TraitMethodSig, TypeExpr, TypeExprKind, TypeParam, UnaryOp,
};
use crate::const_eval;
use crate::diag::{Diagnostic, Span};
use crate::format::{parse_format_string, FormatSegment, FormatSpec};
use crate::types::{
    builtin_signature, is_builtin_name, ConstValue, EnumLayout, EnumVariant, FnSig, IntType,
    ItemInfo, ItemKind, Region, StructField, StructLayout, Ty, MAX_ARGUMENT_WORDS,
    MAX_RETURN_WORDS,
};

/// Validated program facts consumed by the code generator.
pub struct Analysis {
    /// Signatures of every user function (including prelude functions).
    pub signatures: BTreeMap<String, FnSig>,
    /// Checked `const`/`static` items in declaration order.
    pub items: BTreeMap<String, ItemInfo>,
    /// Item names in source declaration order (stable data layout).
    pub item_order: Vec<String>,
    /// Resolved struct layouts in declaration order; `Ty::Struct { index }`
    /// indexes into this table.
    pub structs: Vec<StructLayout>,
    /// Resolved enum layouts in declaration order; `Ty::Enum { index }` indexes
    /// into this table.
    pub enums: Vec<EnumLayout>,
    /// Interned inner/element types for references, slices, and arrays.
    pub type_table: Vec<Ty>,
    /// Vtables needed by `&dyn Trait` coercions: `(trait_index, concrete
    /// target type)` -> concrete method function keys in trait declaration
    /// order.
    pub dyn_vtables: BTreeMap<(u32, Ty), Vec<String>>,
    /// Return type of `main`, which decides the synthesized entry stub.
    pub main_ret: Ty,
}

/// Reference to a user-defined type by table index.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TypeRef {
    Struct(u32),
    Enum(u32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GenericTypeKind {
    Struct,
    Enum,
}

/// Reference to a type name before generic instantiation.
#[derive(Clone, Debug, Eq, PartialEq)]
enum TypeName {
    Concrete(TypeRef),
    Generic(String),
}

/// A value-namespace declaration resolved by name.
#[derive(Clone, Debug, Eq, PartialEq)]
enum ValueTarget {
    Function(String),
    GenericFunction(String),
    Item(String),
    Variant { enum_index: u32, variant: String },
}

/// A type-namespace name brought in by `use`: a module, a concrete type, a
/// generic type template, or a trait.
#[derive(Clone, Debug)]
enum ImportedType {
    Module(String),
    Type(TypeRef),
    Generic(String),
    Trait(String),
}

/// One alias in a module's import table.
#[derive(Clone, Debug, Default)]
struct ImportedName {
    type_namespace: Option<ImportedType>,
    value: Option<ValueTarget>,
}

/// Declaration tables for the module tree plus resolved imports.
struct NameTables {
    module_public: BTreeMap<String, bool>,
    struct_paths: BTreeMap<String, u32>,
    enum_paths: BTreeMap<String, u32>,
    generic_types: BTreeMap<String, (GenericTypeKind, bool)>,
    trait_paths: BTreeMap<String, bool>,
    struct_public: Vec<bool>,
    enum_public: Vec<bool>,
    enum_names: Vec<String>,
    enum_variants: Vec<Vec<String>>,
    function_paths: BTreeMap<String, bool>,
    generic_functions: BTreeMap<String, bool>,
    item_paths: BTreeMap<String, bool>,
    imports: BTreeMap<String, BTreeMap<String, ImportedName>>,
    prelude_types: BTreeMap<String, TypeRef>,
    prelude_values: BTreeMap<String, ValueTarget>,
}

fn is_reserved_type_name(name: &str) -> bool {
    matches!(name, "crate" | "self" | "super" | "_")
}

fn receiver_label(receiver: Option<Receiver>) -> &'static str {
    match receiver {
        Some(Receiver::Value) => "self",
        Some(Receiver::Shared) => "&self",
        Some(Receiver::Mutable) => "&mut self",
        None => "no receiver",
    }
}

fn deduplicate_method_entries(entries: &mut Vec<MethodEntry>) {
    let mut unique: Vec<MethodEntry> = Vec::new();
    for entry in entries.drain(..) {
        if !unique
            .iter()
            .any(|existing| existing.function_key == entry.function_key)
        {
            unique.push(entry);
        }
    }
    *entries = unique;
}

fn module_is_accessible(current_module: &str, declaring_module: &str) -> bool {
    if declaring_module.is_empty() || current_module == declaring_module {
        return true;
    }
    current_module
        .strip_prefix(declaring_module)
        .is_some_and(|rest| rest.starts_with("::"))
}

/// Splits leading `crate`/`self`/`super` prefixes off a path.
fn resolve_prefix<'a>(
    current_module: &str,
    segments: &'a [&'a str],
    span: Span,
) -> Result<(Option<String>, &'a [&'a str]), Diagnostic> {
    match segments[0] {
        "crate" => Ok((Some(String::new()), &segments[1..])),
        "self" => Ok((Some(String::from(current_module)), &segments[1..])),
        "super" => {
            let mut module = String::from(current_module);
            let mut position = 0;
            while position < segments.len() && segments[position] == "super" {
                if module.is_empty() {
                    return Err(Diagnostic::new(
                        "`super` cannot go above the crate root",
                        span,
                    ));
                }
                module = match module.rfind("::") {
                    Some(index) => String::from(&module[..index]),
                    None => String::new(),
                };
                position += 1;
            }
            Ok((Some(module), &segments[position..]))
        }
        _ => Ok((None, segments)),
    }
}

impl NameTables {
    fn build(program: &Program) -> Result<Self, Diagnostic> {
        let mut tables = Self {
            module_public: BTreeMap::new(),
            struct_paths: BTreeMap::new(),
            enum_paths: BTreeMap::new(),
            generic_types: BTreeMap::new(),
            trait_paths: BTreeMap::new(),
            struct_public: Vec::new(),
            enum_public: Vec::new(),
            enum_names: Vec::new(),
            enum_variants: Vec::new(),
            function_paths: BTreeMap::new(),
            generic_functions: BTreeMap::new(),
            item_paths: BTreeMap::new(),
            imports: BTreeMap::new(),
            prelude_types: BTreeMap::new(),
            prelude_values: BTreeMap::new(),
        };
        tables.module_public.insert(String::new(), true);
        for module in &program.modules {
            let last = module.path.rsplit("::").next().unwrap_or(&module.path);
            if is_primitive_type_name(last) {
                return Err(Diagnostic::new(
                    format!("module name `{last}` conflicts with a built-in type"),
                    module.span,
                ));
            }
            if is_reserved_type_name(last) {
                return Err(Diagnostic::new(
                    format!("module name `{last}` is reserved"),
                    module.span,
                ));
            }
            if tables
                .module_public
                .insert(module.path.clone(), module.public)
                .is_some()
            {
                return Err(Diagnostic::new(
                    format!("module `{}` is defined more than once", module.path),
                    module.span,
                ));
            }
        }

        let mut next_struct = 0u32;
        for definition in program.structs.iter() {
            if is_primitive_type_name(&definition.name) {
                return Err(Diagnostic::new(
                    format!(
                        "struct name `{}` conflicts with a built-in type",
                        definition.name
                    ),
                    definition.name_span,
                ));
            }
            if is_reserved_type_name(&definition.name) {
                return Err(Diagnostic::new(
                    format!("struct name `{}` is reserved", definition.name),
                    definition.name_span,
                ));
            }
            let canonical = qualified_name(&definition.module, &definition.name);
            if tables.struct_paths.contains_key(&canonical) {
                return Err(Diagnostic::new(
                    format!("struct `{}` is defined more than once", definition.name),
                    definition.name_span,
                ));
            }
            if tables.enum_paths.contains_key(&canonical)
                || tables.generic_types.contains_key(&canonical)
                || tables.module_public.contains_key(&canonical)
            {
                return Err(Diagnostic::new(
                    format!("type `{canonical}` is defined more than once"),
                    definition.name_span,
                ));
            }
            if definition.fields.is_empty() {
                return Err(Diagnostic::new(
                    format!("struct `{}` must have at least one field", definition.name),
                    definition.name_span,
                ));
            }
            let mut seen_fields: BTreeMap<String, ()> = BTreeMap::new();
            for field in &definition.fields {
                if seen_fields.insert(field.name.clone(), ()).is_some() {
                    return Err(Diagnostic::new(
                        format!(
                            "field `{}` is defined more than once in struct `{}`",
                            field.name, definition.name
                        ),
                        field.name_span,
                    ));
                }
            }
            if definition.type_params.is_empty() && definition.lifetime_params.is_empty() {
                tables.struct_paths.insert(canonical, next_struct);
                tables.struct_public.push(definition.public);
                next_struct += 1;
            } else {
                tables
                    .generic_types
                    .insert(canonical, (GenericTypeKind::Struct, definition.public));
            }
        }

        let mut next_enum = 0u32;
        for definition in program.enums.iter() {
            if is_primitive_type_name(&definition.name) {
                return Err(Diagnostic::new(
                    format!(
                        "enum name `{}` conflicts with a built-in type",
                        definition.name
                    ),
                    definition.name_span,
                ));
            }
            if is_reserved_type_name(&definition.name) {
                return Err(Diagnostic::new(
                    format!("enum name `{}` is reserved", definition.name),
                    definition.name_span,
                ));
            }
            let canonical = qualified_name(&definition.module, &definition.name);
            if tables.enum_paths.contains_key(&canonical) {
                return Err(Diagnostic::new(
                    format!("enum `{}` is defined more than once", definition.name),
                    definition.name_span,
                ));
            }
            if tables.struct_paths.contains_key(&canonical)
                || tables.generic_types.contains_key(&canonical)
                || tables.module_public.contains_key(&canonical)
            {
                return Err(Diagnostic::new(
                    format!("type `{canonical}` is defined more than once"),
                    definition.name_span,
                ));
            }
            if definition.variants.is_empty() {
                return Err(Diagnostic::new(
                    format!("enum `{}` must have at least one variant", definition.name),
                    definition.name_span,
                ));
            }
            let mut seen_variants: BTreeMap<String, ()> = BTreeMap::new();
            for variant in &definition.variants {
                if seen_variants.insert(variant.name.clone(), ()).is_some() {
                    return Err(Diagnostic::new(
                        format!(
                            "variant `{}` is defined more than once in enum `{}`",
                            variant.name, definition.name
                        ),
                        variant.name_span,
                    ));
                }
            }
            if definition.type_params.is_empty() && definition.lifetime_params.is_empty() {
                tables.enum_paths.insert(canonical, next_enum);
                tables.enum_public.push(definition.public);
                tables
                    .enum_names
                    .push(qualified_name(&definition.module, &definition.name));
                tables
                    .enum_variants
                    .push(definition.variants.iter().map(|v| v.name.clone()).collect());
                next_enum += 1;
            } else {
                tables
                    .generic_types
                    .insert(canonical, (GenericTypeKind::Enum, definition.public));
            }
        }

        for definition in &program.structs {
            if definition
                .type_params
                .iter()
                .any(|param| !param.bounds.is_empty())
            {
                return Err(Diagnostic::new(
                    "trait bounds on struct and enum type parameters are not supported in rustz 0.1",
                    definition.name_span,
                ));
            }
        }
        for definition in &program.enums {
            if definition
                .type_params
                .iter()
                .any(|param| !param.bounds.is_empty())
            {
                return Err(Diagnostic::new(
                    "trait bounds on struct and enum type parameters are not supported in rustz 0.1",
                    definition.name_span,
                ));
            }
        }
        for definition in &program.traits {
            if is_primitive_type_name(&definition.name) {
                return Err(Diagnostic::new(
                    format!(
                        "trait name `{}` conflicts with a built-in type",
                        definition.name
                    ),
                    definition.name_span,
                ));
            }
            if is_reserved_type_name(&definition.name) {
                return Err(Diagnostic::new(
                    format!("trait name `{}` is reserved", definition.name),
                    definition.name_span,
                ));
            }
            let canonical = qualified_name(&definition.module, &definition.name);
            if tables.struct_paths.contains_key(&canonical)
                || tables.enum_paths.contains_key(&canonical)
                || tables.generic_types.contains_key(&canonical)
                || tables.trait_paths.contains_key(&canonical)
                || tables.module_public.contains_key(&canonical)
            {
                return Err(Diagnostic::new(
                    format!("type `{canonical}` is defined more than once"),
                    definition.name_span,
                ));
            }
            tables.trait_paths.insert(canonical, definition.public);
        }

        for function in &program.functions {
            if is_builtin_name(&function.name) {
                return Err(Diagnostic::new(
                    format!(
                        "`{}` is a compiler builtin and cannot be redefined",
                        function.name
                    ),
                    function.name_span,
                ));
            }
            if function.name == "_start" {
                return Err(Diagnostic::new(
                    "`_start` is reserved: rustz generates the process entry stub; define `fn main()` instead",
                    function.name_span,
                ));
            }
            let canonical = qualified_name(&function.module, &function.name);
            if tables.function_paths.contains_key(&canonical)
                || tables.generic_functions.contains_key(&canonical)
                || tables.item_paths.contains_key(&canonical)
            {
                return Err(Diagnostic::new(
                    format!("function `{}` is defined more than once", function.name),
                    function.name_span,
                ));
            }
            if function.type_params.is_empty() {
                tables.function_paths.insert(canonical, function.public);
            } else {
                tables.generic_functions.insert(canonical, function.public);
            }
        }

        for item in &program.items {
            if is_builtin_name(&item.name) {
                return Err(Diagnostic::new(
                    format!(
                        "`{}` is a compiler builtin and cannot be redefined",
                        item.name
                    ),
                    item.name_span,
                ));
            }
            if item.name == "_start" {
                return Err(Diagnostic::new(
                    "`_start` is reserved: rustz generates the process entry stub",
                    item.name_span,
                ));
            }
            let canonical = qualified_name(&item.module, &item.name);
            if tables.function_paths.contains_key(&canonical) {
                return Err(Diagnostic::new(
                    format!("`{}` is already defined as a function", item.name),
                    item.name_span,
                ));
            }
            if tables.item_paths.contains_key(&canonical) {
                return Err(Diagnostic::new(
                    format!("`{}` is defined more than once", item.name),
                    item.name_span,
                ));
            }
            tables.item_paths.insert(canonical, item.public);
        }

        for name in &program.prelude_types {
            if let Some(&index) = tables.struct_paths.get(name) {
                tables
                    .prelude_types
                    .insert(name.clone(), TypeRef::Struct(index));
            } else if let Some(&index) = tables.enum_paths.get(name) {
                tables
                    .prelude_types
                    .insert(name.clone(), TypeRef::Enum(index));
            } else {
                return Err(Diagnostic::without_span(format!(
                    "internal prelude error: unknown prelude type `{name}`"
                )));
            }
        }
        for name in &program.prelude_values {
            if tables.function_paths.contains_key(name) {
                tables
                    .prelude_values
                    .insert(name.clone(), ValueTarget::Function(name.clone()));
            } else if tables.item_paths.contains_key(name) {
                tables
                    .prelude_values
                    .insert(name.clone(), ValueTarget::Item(name.clone()));
            } else {
                return Err(Diagnostic::without_span(format!(
                    "internal prelude error: unknown prelude value `{name}`"
                )));
            }
        }
        Ok(tables)
    }

    fn check_private(
        &self,
        current_module: &str,
        declaring_module: &str,
        public: bool,
        description: &str,
        canonical: &str,
        span: Span,
    ) -> Result<(), Diagnostic> {
        if public || module_is_accessible(current_module, declaring_module) {
            Ok(())
        } else {
            Err(Diagnostic::new(
                format!("{description} `{canonical}` is private"),
                span,
            ))
        }
    }

    fn lookup_child_module(
        &self,
        parent: &str,
        segment: &str,
        current_module: &str,
        span: Span,
    ) -> Result<Option<String>, Diagnostic> {
        let child = qualified_name(parent, segment);
        let Some(&public) = self.module_public.get(&child) else {
            return Ok(None);
        };
        self.check_private(current_module, parent, public, "module", &child, span)?;
        Ok(Some(child))
    }

    fn lookup_type_in_module(
        &self,
        module: &str,
        segment: &str,
        current_module: &str,
        span: Span,
    ) -> Result<Option<TypeRef>, Diagnostic> {
        let canonical = qualified_name(module, segment);
        if let Some(&index) = self.struct_paths.get(&canonical) {
            self.check_private(
                current_module,
                module,
                self.struct_public[index as usize],
                "struct",
                &canonical,
                span,
            )?;
            return Ok(Some(TypeRef::Struct(index)));
        }
        if let Some(&index) = self.enum_paths.get(&canonical) {
            self.check_private(
                current_module,
                module,
                self.enum_public[index as usize],
                "enum",
                &canonical,
                span,
            )?;
            return Ok(Some(TypeRef::Enum(index)));
        }
        Ok(None)
    }

    fn lookup_generic_type_in_module(
        &self,
        module: &str,
        segment: &str,
        current_module: &str,
        span: Span,
    ) -> Result<Option<String>, Diagnostic> {
        let canonical = qualified_name(module, segment);
        match self.generic_types.get(&canonical) {
            Some(&(_, public)) => {
                self.check_private(current_module, module, public, "type", &canonical, span)?;
                Ok(Some(canonical))
            }
            None => Ok(None),
        }
    }

    /// Looks up either a concrete type or a generic type template.
    fn lookup_type_name_in_module(
        &self,
        module: &str,
        segment: &str,
        current_module: &str,
        span: Span,
    ) -> Result<Option<TypeName>, Diagnostic> {
        if let Some(concrete) = self.lookup_type_in_module(module, segment, current_module, span)? {
            return Ok(Some(TypeName::Concrete(concrete)));
        }
        if let Some(generic) =
            self.lookup_generic_type_in_module(module, segment, current_module, span)?
        {
            return Ok(Some(TypeName::Generic(generic)));
        }
        Ok(None)
    }

    fn lookup_trait_in_module(
        &self,
        module: &str,
        segment: &str,
        current_module: &str,
        span: Span,
    ) -> Result<Option<String>, Diagnostic> {
        let canonical = qualified_name(module, segment);
        match self.trait_paths.get(&canonical) {
            Some(&public) => {
                self.check_private(current_module, module, public, "trait", &canonical, span)?;
                Ok(Some(canonical))
            }
            None => Ok(None),
        }
    }

    fn walk_trait_path(
        &self,
        mut module: String,
        segments: &[&str],
        current_module: &str,
        span: Span,
    ) -> Result<Option<String>, Diagnostic> {
        let Some((last, leading)) = segments.split_last() else {
            return Ok(None);
        };
        for segment in leading {
            match self.lookup_child_module(&module, segment, current_module, span)? {
                Some(child) => module = child,
                None => return Ok(None),
            }
        }
        self.lookup_trait_in_module(&module, last, current_module, span)
    }

    fn resolve_trait_path(
        &self,
        current_module: &str,
        path: &str,
        span: Span,
    ) -> Result<Option<String>, Diagnostic> {
        let segments: Vec<&str> = path.split("::").collect();
        let (start, remaining) = resolve_prefix(current_module, &segments, span)?;
        match start {
            Some(module) => self.walk_trait_path(module, remaining, current_module, span),
            None => {
                let first = remaining[0];
                let rest = &remaining[1..];
                if let Some(imported) = self
                    .imports
                    .get(current_module)
                    .and_then(|imports| imports.get(first))
                {
                    match &imported.type_namespace {
                        Some(ImportedType::Trait(trait_key)) if rest.is_empty() => {
                            return Ok(Some(trait_key.clone()));
                        }
                        Some(ImportedType::Module(module)) => {
                            return self.walk_trait_path(
                                module.clone(),
                                rest,
                                current_module,
                                span,
                            );
                        }
                        _ => return Ok(None),
                    }
                }
                if let Some(child) =
                    self.lookup_child_module(current_module, first, current_module, span)?
                {
                    return self.walk_trait_path(child, rest, current_module, span);
                }
                if rest.is_empty() {
                    return self.lookup_trait_in_module(
                        current_module,
                        first,
                        current_module,
                        span,
                    );
                }
                Ok(None)
            }
        }
    }

    fn lookup_value_in_module(
        &self,
        module: &str,
        segment: &str,
        current_module: &str,
        span: Span,
    ) -> Result<Option<ValueTarget>, Diagnostic> {
        let canonical = qualified_name(module, segment);
        if let Some(&public) = self.function_paths.get(&canonical) {
            self.check_private(current_module, module, public, "function", &canonical, span)?;
            return Ok(Some(ValueTarget::Function(canonical)));
        }
        if let Some(&public) = self.generic_functions.get(&canonical) {
            self.check_private(current_module, module, public, "function", &canonical, span)?;
            return Ok(Some(ValueTarget::GenericFunction(canonical)));
        }
        if let Some(&public) = self.item_paths.get(&canonical) {
            self.check_private(current_module, module, public, "item", &canonical, span)?;
            return Ok(Some(ValueTarget::Item(canonical)));
        }
        Ok(None)
    }

    fn lookup_variant(
        &self,
        type_ref: TypeRef,
        variant: &str,
        span: Span,
    ) -> Result<Option<ValueTarget>, Diagnostic> {
        match type_ref {
            TypeRef::Struct(_) => Ok(None),
            TypeRef::Enum(index) => {
                if self.enum_variants[index as usize]
                    .iter()
                    .any(|name| name == variant)
                {
                    Ok(Some(ValueTarget::Variant {
                        enum_index: index,
                        variant: String::from(variant),
                    }))
                } else {
                    Err(Diagnostic::new(
                        format!(
                            "enum `{}` has no variant `{variant}`",
                            self.enum_names[index as usize]
                        ),
                        span,
                    ))
                }
            }
        }
    }

    fn walk_type_path(
        &self,
        mut module: String,
        segments: &[&str],
        current_module: &str,
        span: Span,
    ) -> Result<Option<TypeName>, Diagnostic> {
        let Some((last, leading)) = segments.split_last() else {
            return Ok(None);
        };
        for segment in leading {
            match self.lookup_child_module(&module, segment, current_module, span)? {
                Some(child) => module = child,
                None => return Ok(None),
            }
        }
        self.lookup_type_name_in_module(&module, last, current_module, span)
    }

    fn walk_module_path(
        &self,
        mut module: String,
        segments: &[&str],
        current_module: &str,
        span: Span,
    ) -> Result<Option<String>, Diagnostic> {
        for segment in segments {
            match self.lookup_child_module(&module, segment, current_module, span)? {
                Some(child) => module = child,
                None => return Ok(None),
            }
        }
        Ok(Some(module))
    }

    fn walk_value_path(
        &self,
        mut module: String,
        segments: &[&str],
        current_module: &str,
        span: Span,
    ) -> Result<Option<ValueTarget>, Diagnostic> {
        for (position, segment) in segments.iter().enumerate() {
            let remaining = &segments[position + 1..];
            if remaining.is_empty() {
                return self.lookup_value_in_module(&module, segment, current_module, span);
            }
            if let Some(child) = self.lookup_child_module(&module, segment, current_module, span)? {
                module = child;
                continue;
            }
            if remaining.len() == 1
                && let Some(type_ref) =
                    self.lookup_type_in_module(&module, segment, current_module, span)?
            {
                return self.lookup_variant(type_ref, remaining[0], span);
            }
            return Ok(None);
        }
        Ok(None)
    }

    fn resolve_module_path(
        &self,
        current_module: &str,
        path: &str,
        span: Span,
    ) -> Result<Option<String>, Diagnostic> {
        let segments: Vec<&str> = path.split("::").collect();
        let (start, remaining) = resolve_prefix(current_module, &segments, span)?;
        match start {
            Some(module) => self.walk_module_path(module, remaining, current_module, span),
            None => {
                let first = remaining[0];
                let rest = &remaining[1..];
                if let Some(imported) = self
                    .imports
                    .get(current_module)
                    .and_then(|imports| imports.get(first))
                {
                    if let Some(ImportedType::Module(module)) = &imported.type_namespace {
                        return self.walk_module_path(module.clone(), rest, current_module, span);
                    }
                    return Ok(None);
                }
                if let Some(child) =
                    self.lookup_child_module(current_module, first, current_module, span)?
                {
                    return self.walk_module_path(child, rest, current_module, span);
                }
                Ok(None)
            }
        }
    }

    fn resolve_type_path(
        &self,
        current_module: &str,
        path: &str,
        span: Span,
    ) -> Result<Option<TypeName>, Diagnostic> {
        let segments: Vec<&str> = path.split("::").collect();
        let (start, remaining) = resolve_prefix(current_module, &segments, span)?;
        match start {
            Some(module) => self.walk_type_path(module, remaining, current_module, span),
            None => {
                let first = remaining[0];
                let rest = &remaining[1..];
                if let Some(imported) = self
                    .imports
                    .get(current_module)
                    .and_then(|imports| imports.get(first))
                {
                    match &imported.type_namespace {
                        Some(ImportedType::Module(module)) => {
                            return self.walk_type_path(module.clone(), rest, current_module, span);
                        }
                        Some(ImportedType::Type(type_ref)) if rest.is_empty() => {
                            return Ok(Some(TypeName::Concrete(*type_ref)));
                        }
                        Some(ImportedType::Generic(template)) if rest.is_empty() => {
                            return Ok(Some(TypeName::Generic(template.clone())));
                        }
                        _ => return Ok(None),
                    }
                }
                if let Some(child) =
                    self.lookup_child_module(current_module, first, current_module, span)?
                {
                    return self.walk_type_path(child, rest, current_module, span);
                }
                if rest.is_empty() {
                    if let Some(found) = self.lookup_type_name_in_module(
                        current_module,
                        first,
                        current_module,
                        span,
                    )? {
                        return Ok(Some(found));
                    }
                    if let Some(found) = self.prelude_types.get(first) {
                        return Ok(Some(TypeName::Concrete(*found)));
                    }
                }
                Ok(None)
            }
        }
    }

    fn resolve_value_path(
        &self,
        current_module: &str,
        path: &str,
        span: Span,
    ) -> Result<Option<ValueTarget>, Diagnostic> {
        let segments: Vec<&str> = path.split("::").collect();
        let (start, remaining) = resolve_prefix(current_module, &segments, span)?;
        match start {
            Some(module) => self.walk_value_path(module, remaining, current_module, span),
            None => {
                let first = remaining[0];
                let rest = &remaining[1..];
                if let Some(imported) = self
                    .imports
                    .get(current_module)
                    .and_then(|imports| imports.get(first))
                {
                    if rest.is_empty() {
                        return Ok(imported.value.clone());
                    }
                    match &imported.type_namespace {
                        Some(ImportedType::Module(module)) => {
                            return self.walk_value_path(
                                module.clone(),
                                rest,
                                current_module,
                                span,
                            );
                        }
                        Some(ImportedType::Type(TypeRef::Enum(index))) if rest.len() == 1 => {
                            return self.lookup_variant(TypeRef::Enum(*index), rest[0], span);
                        }
                        _ => return Ok(None),
                    }
                }
                if rest.is_empty() {
                    if let Some(value) =
                        self.lookup_value_in_module(current_module, first, current_module, span)?
                    {
                        return Ok(Some(value));
                    }
                    if let Some(value) = self.prelude_values.get(first) {
                        return Ok(Some(value.clone()));
                    }
                    return Ok(None);
                }
                if let Some(child) =
                    self.lookup_child_module(current_module, first, current_module, span)?
                {
                    return self.walk_value_path(child, rest, current_module, span);
                }
                if let Some(type_ref) =
                    self.lookup_type_in_module(current_module, first, current_module, span)?
                {
                    if rest.len() == 1 {
                        return self.lookup_variant(type_ref, rest[0], span);
                    }
                    return Ok(None);
                }
                if let Some(type_ref) = self.prelude_types.get(first).copied()
                    && rest.len() == 1
                {
                    return self.lookup_variant(type_ref, rest[0], span);
                }
                Ok(None)
            }
        }
    }

    fn insert_import(
        &mut self,
        module: &str,
        alias: &str,
        imported: ImportedName,
        span: Span,
    ) -> Result<(), Diagnostic> {
        if is_reserved_type_name(alias) {
            return Err(Diagnostic::new(
                format!("the name `{alias}` is reserved and cannot be imported"),
                span,
            ));
        }
        let canonical = qualified_name(module, alias);
        if imported.type_namespace.is_some()
            && (self.struct_paths.contains_key(&canonical)
                || self.enum_paths.contains_key(&canonical)
                || self.generic_types.contains_key(&canonical)
                || self.trait_paths.contains_key(&canonical)
                || self.module_public.contains_key(&canonical))
        {
            return Err(Diagnostic::new(
                format!("the name `{alias}` is defined multiple times in this scope"),
                span,
            ));
        }
        if imported.value.is_some()
            && (self.function_paths.contains_key(&canonical)
                || self.generic_functions.contains_key(&canonical)
                || self.item_paths.contains_key(&canonical))
        {
            return Err(Diagnostic::new(
                format!("the name `{alias}` is defined multiple times in this scope"),
                span,
            ));
        }
        let entry = self
            .imports
            .entry(String::from(module))
            .or_default()
            .entry(String::from(alias))
            .or_default();
        if imported.type_namespace.is_some() && entry.type_namespace.is_some() {
            return Err(Diagnostic::new(
                format!("the name `{alias}` is defined multiple times in this scope"),
                span,
            ));
        }
        if imported.value.is_some() && entry.value.is_some() {
            return Err(Diagnostic::new(
                format!("the name `{alias}` is defined multiple times in this scope"),
                span,
            ));
        }
        if imported.type_namespace.is_some() {
            entry.type_namespace = imported.type_namespace;
        }
        if imported.value.is_some() {
            entry.value = imported.value;
        }
        Ok(())
    }

    fn resolve_imports(program: &Program, tables: &mut Self) -> Result<(), Diagnostic> {
        let mut pending: Vec<usize> = (0..program.uses.len()).collect();
        while !pending.is_empty() {
            let mut progress = false;
            let mut still_pending = Vec::new();
            for index in pending {
                let declaration = &program.uses[index];
                let module = tables.resolve_module_path(
                    &declaration.module,
                    &declaration.path,
                    declaration.span,
                )?;
                let ty = tables.resolve_type_path(
                    &declaration.module,
                    &declaration.path,
                    declaration.span,
                )?;
                let trait_target = tables.resolve_trait_path(
                    &declaration.module,
                    &declaration.path,
                    declaration.span,
                )?;
                let value = tables.resolve_value_path(
                    &declaration.module,
                    &declaration.path,
                    declaration.span,
                )?;
                if module.is_none() && ty.is_none() && trait_target.is_none() && value.is_none() {
                    still_pending.push(index);
                    continue;
                }
                if matches!(value, Some(ValueTarget::Variant { .. })) {
                    return Err(Diagnostic::new(
                        "importing enum variants is not supported in rustz 0.1; import the enum type instead",
                        declaration.span,
                    ));
                }
                let type_namespace = match (module, ty, trait_target) {
                    (Some(module), _, _) => Some(ImportedType::Module(module)),
                    (None, Some(TypeName::Concrete(type_ref)), _) => {
                        Some(ImportedType::Type(type_ref))
                    }
                    (None, Some(TypeName::Generic(template)), _) => {
                        Some(ImportedType::Generic(template))
                    }
                    (None, None, Some(trait_key)) => Some(ImportedType::Trait(trait_key)),
                    (None, None, None) => None,
                };
                tables.insert_import(
                    &declaration.module,
                    &declaration.alias,
                    ImportedName {
                        type_namespace,
                        value,
                    },
                    declaration.span,
                )?;
                progress = true;
            }
            if !progress {
                let declaration = &program.uses[still_pending[0]];
                return Err(Diagnostic::new(
                    format!("unresolved import `{}`", declaration.path),
                    declaration.span,
                ));
            }
            pending = still_pending;
        }
        Ok(())
    }
}

fn is_primitive_type_name(name: &str) -> bool {
    matches!(
        name,
        "i8" | "i16"
            | "i32"
            | "i64"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "usize"
            | "bool"
            | "str"
            | "()"
            | "!"
    )
}

/// Interns an aggregate type argument into the type table.
fn intern_type(elements: &mut Vec<Ty>, ty: Ty) -> u32 {
    if let Some(position) = elements.iter().position(|existing| *existing == ty) {
        return position as u32;
    }
    let index = elements.len() as u32;
    elements.push(ty);
    index
}

/// Validates and constructs a fixed-size array type, bounding the total to
/// `MAX_RETURN_WORDS` so array values fit the return register set.
fn make_array_type(
    type_table: &mut Vec<Ty>,
    element_ty: Ty,
    length: u64,
    span: Span,
) -> Result<Ty, Diagnostic> {
    if matches!(
        element_ty,
        Ty::Unit | Ty::Never | Ty::Ref { .. } | Ty::Slice { .. } | Ty::Dyn { .. }
    ) {
        return Err(Diagnostic::new(
            format!(
                "array element type `{}` is not supported",
                element_ty.name()
            ),
            span,
        ));
    }
    if length == 0 {
        return Err(Diagnostic::new("array length must be at least 1", span));
    }
    let length_usize =
        usize::try_from(length).map_err(|_| Diagnostic::new("array length is too large", span))?;
    let words = length_usize
        .checked_mul(element_ty.words())
        .ok_or_else(|| Diagnostic::new("array is too large", span))?;
    if words > MAX_RETURN_WORDS {
        return Err(Diagnostic::new(
            format!("array occupies {words} words; rustz supports at most {MAX_RETURN_WORDS}"),
            span,
        ));
    }
    let element = intern_type(type_table, element_ty);
    Ok(Ty::Array {
        element,
        length: length as u32,
        words,
    })
}

/// Validates and constructs a one-word reference type `&T` / `&mut T`.
fn make_ref_type(
    type_table: &mut Vec<Ty>,
    inner_ty: Ty,
    mutable: bool,
    region: Region,
    span: Span,
) -> Result<Ty, Diagnostic> {
    if matches!(inner_ty, Ty::Dyn { .. }) {
        return Err(Diagnostic::new(
            "cannot take a reference to a trait object",
            span,
        ));
    }
    if matches!(inner_ty, Ty::Unit | Ty::Never) {
        return Err(Diagnostic::new(
            format!(
                "cannot take a reference to a value of type `{}`",
                inner_ty.name()
            ),
            span,
        ));
    }
    let inner = intern_type(type_table, inner_ty);
    Ok(Ty::Ref {
        inner,
        inner_words: inner_ty.words(),
        mutable,
        region,
    })
}

/// Validates and constructs a two-word slice type `&[T]` / `&mut [T]`.
fn make_slice_type(
    type_table: &mut Vec<Ty>,
    element_ty: Ty,
    mutable: bool,
    region: Region,
    span: Span,
) -> Result<Ty, Diagnostic> {
    if matches!(
        element_ty,
        Ty::Unit | Ty::Never | Ty::Ref { .. } | Ty::Slice { .. } | Ty::Dyn { .. }
    ) {
        return Err(Diagnostic::new(
            format!(
                "slice element type `{}` is not supported",
                element_ty.name()
            ),
            span,
        ));
    }
    let element = intern_type(type_table, element_ty);
    Ok(Ty::Slice {
        element,
        element_words: element_ty.words(),
        mutable,
        region,
    })
}

/// A stable key for a [`Region`] inside a concrete aggregate instance name.
/// Named regions key on their interned id (display names are not unique
/// across signatures); the remaining variants get fixed spellings.
fn region_key(region: Region) -> String {
    match region {
        Region::Named(id) => alloc::format!("'r{id}"),
        Region::Static => String::from("'static"),
        Region::Local => String::from("'?local"),
        Region::Temp => String::from("'?temp"),
        Region::Infer => String::from("'?infer"),
    }
}

/// Outlives rank for region subsumption in shared positions:
/// `Temp < Local < Named < 'static`, matching [`Checker::meet_regions`].
/// `Infer` ranks below everything but is handled as a wildcard before this
/// is consulted.
fn region_rank(region: Region) -> u8 {
    match region {
        Region::Temp => 0,
        Region::Local => 1,
        Region::Named(_) => 2,
        Region::Static => 3,
        Region::Infer => 0,
    }
}

/// The top-level lifetime region of a reference or slice type.
fn top_region(ty: Ty) -> Option<Region> {
    match ty {
        Ty::Ref { region, .. } | Ty::Slice { region, .. } | Ty::Dyn { region, .. } => Some(region),
        _ => None,
    }
}

/// Mutable access to a type's top-level lifetime region.
fn top_region_mut(ty: &mut Ty) -> Option<&mut Region> {
    match ty {
        Ty::Ref { region, .. } | Ty::Slice { region, .. } | Ty::Dyn { region, .. } => Some(region),
        _ => None,
    }
}

/// When `actual` and `expected` are both references or both slices with the
/// same shape, returns their regions and mutability for compatibility
/// checking.
fn same_borrow_shape(actual: Ty, expected: Ty) -> Option<(Region, Region, bool)> {
    match (actual, expected) {
        (
            Ty::Ref {
                inner: actual_inner,
                inner_words: actual_words,
                mutable: actual_mutable,
                region: actual_region,
            },
            Ty::Ref {
                inner: expected_inner,
                inner_words: expected_words,
                mutable: expected_mutable,
                region: expected_region,
            },
        ) if actual_inner == expected_inner
            && actual_words == expected_words
            && actual_mutable == expected_mutable =>
        {
            Some((actual_region, expected_region, actual_mutable))
        }
        (
            Ty::Slice {
                element: actual_element,
                element_words: actual_words,
                mutable: actual_mutable,
                region: actual_region,
            },
            Ty::Slice {
                element: expected_element,
                element_words: expected_words,
                mutable: expected_mutable,
                region: expected_region,
            },
        ) if actual_element == expected_element
            && actual_words == expected_words
            && actual_mutable == expected_mutable =>
        {
            Some((actual_region, expected_region, actual_mutable))
        }
        (
            Ty::Dyn {
                trait_index: actual_trait,
                mutable: actual_mutable,
                region: actual_region,
            },
            Ty::Dyn {
                trait_index: expected_trait,
                mutable: expected_mutable,
                region: expected_region,
            },
        ) if actual_trait == expected_trait && actual_mutable == expected_mutable => {
            Some((actual_region, expected_region, actual_mutable))
        }
        _ => None,
    }
}

/// Whether `ty` is a mutable borrow (`&mut T`, `&mut [T]`, `&mut dyn Trait`).
/// Mutable borrows are the only non-`Copy` types in rustz's subset: shared
/// references, integers, booleans, `str`, structs, enums, and arrays are all
/// bitwise-copyable values.
fn is_mut_borrow_ty(ty: Ty) -> bool {
    matches!(
        ty,
        Ty::Ref { mutable: true, .. }
            | Ty::Slice { mutable: true, .. }
            | Ty::Dyn { mutable: true, .. }
    )
}

/// Whether `ty` is a non-`Copy` type whose binding is tracked for moves.
fn is_noncopy_ty(ty: Ty) -> bool {
    is_mut_borrow_ty(ty)
}

/// Whether `expr` is a place expression whose root binding is read in place
/// context (used to decide whether a method receiver or call argument gets
/// implicit reborrow rather than move semantics).
fn expr_is_place(expr: &Expr) -> bool {
    matches!(
        expr.kind,
        ExprKind::Var(_) | ExprKind::Deref { .. } | ExprKind::Field { .. } | ExprKind::Index { .. }
    )
}

/// Replaces a top-level [`Region::Named`] region with [`Region::Infer`] so a
/// call argument is not rejected for a region the callee will bind; `Static`
/// and concrete regions are preserved.
fn erase_top_region(ty: Ty) -> Ty {
    match ty {
        Ty::Ref {
            inner,
            inner_words,
            mutable,
            region: Region::Named(_),
        } => Ty::Ref {
            inner,
            inner_words,
            mutable,
            region: Region::Infer,
        },
        Ty::Slice {
            element,
            element_words,
            mutable,
            region: Region::Named(_),
        } => Ty::Slice {
            element,
            element_words,
            mutable,
            region: Region::Infer,
        },
        Ty::Dyn {
            trait_index,
            mutable,
            region: Region::Named(_),
        } => Ty::Dyn {
            trait_index,
            mutable,
            region: Region::Infer,
        },
        _ => ty,
    }
}

/// Type equality ignoring the top-level lifetime region of references and
/// slices; used where a receiver's region is bound freely at the call.
fn types_compatible_ignoring_region(actual: Ty, expected: Ty) -> bool {
    actual == expected || same_borrow_shape(actual, expected).is_some()
}

/// Returns `ty` with its top-level region replaced by `region`.
fn set_top_region(ty: Ty, region: Region) -> Ty {
    match ty {
        Ty::Ref {
            inner,
            inner_words,
            mutable,
            ..
        } => Ty::Ref {
            inner,
            inner_words,
            mutable,
            region,
        },
        Ty::Slice {
            element,
            element_words,
            mutable,
            ..
        } => Ty::Slice {
            element,
            element_words,
            mutable,
            region,
        },
        Ty::Dyn {
            trait_index,
            mutable,
            ..
        } => Ty::Dyn {
            trait_index,
            mutable,
            region,
        },
        _ => ty,
    }
}

/// Resolves a method or trait-method signature under its declared lifetime
/// parameters: elided regions are interned, the return region is elided,
/// and unused/undeclared lifetimes are diagnosed. Returns the parameter
/// types (with a leading `self` type when the method has a receiver) and
/// the return type.
#[allow(clippy::too_many_arguments)]
fn resolve_method_signature(
    env: &mut TypeEnv,
    module: &str,
    lifetime_params: &[String],
    receiver: Option<Receiver>,
    target: Ty,
    params: &[Param],
    ret: &Option<TypeExpr>,
    parameters: &BTreeMap<String, Ty>,
    span: Span,
) -> Result<(Vec<Ty>, Ty), Diagnostic> {
    let lifetimes = env.begin_signature_lifetimes(lifetime_params);
    let has_self_receiver = matches!(receiver, Some(Receiver::Shared) | Some(Receiver::Mutable));
    let mut param_tys = Vec::with_capacity(params.len() + usize::from(receiver.is_some()));
    if let Some(receiver_kind) = receiver {
        let receiver_ty = match receiver_kind {
            Receiver::Value => target,
            Receiver::Shared => {
                make_ref_type(&mut env.type_table, target, false, Region::Infer, span)?
            }
            Receiver::Mutable => {
                make_ref_type(&mut env.type_table, target, true, Region::Infer, span)?
            }
        };
        param_tys.push(receiver_ty);
    }
    for param in params {
        let ty = env.resolve(module, &param.ty, parameters)?;
        if ty == Ty::Never {
            return Err(Diagnostic::new(
                "the never type `!` cannot be used as a parameter type",
                param.ty.span,
            ));
        }
        param_tys.push(ty);
    }
    let mut ret_ty = match ret {
        Some(ty) => env.resolve(module, ty, parameters)?,
        None => Ty::Unit,
    };
    env.elide_lifetimes(&mut param_tys, &mut ret_ty, has_self_receiver, span)?;
    env.finish_signature_lifetimes(&lifetimes, span)?;
    Ok((param_tys, ret_ty))
}

/// Replaces a type's top-level [`Region::Named`] id with its de Bruijn-style
/// index in `map`, assigning fresh indices in first-appearance order. Used
/// to compare two method signatures whose lifetime parameters may be named
/// differently but must share the same region structure.
fn remap_region(ty: Ty, map: &mut BTreeMap<u32, u32>, next: &mut u32) -> Ty {
    let Some(Region::Named(id)) = top_region(ty) else {
        return ty;
    };
    let new_id = match map.get(&id) {
        Some(&mapped) => mapped,
        None => {
            let mapped = *next;
            *next += 1;
            map.insert(id, mapped);
            mapped
        }
    };
    set_top_region(ty, Region::Named(new_id))
}

/// Normalizes the top-level regions of a resolved method signature so two
/// signatures with alpha-equivalent lifetimes compare equal.
fn normalize_signature_regions(param_tys: &[Ty], ret: Ty) -> (Vec<Ty>, Ty) {
    let mut map = BTreeMap::new();
    let mut next = 0u32;
    let params = param_tys
        .iter()
        .map(|ty| remap_region(*ty, &mut map, &mut next))
        .collect();
    let ret = remap_region(ret, &mut map, &mut next);
    (params, ret)
}

/// Generic declaration templates (canonical path -> AST definition).
#[derive(Default)]
struct GenericTemplates {
    structs: BTreeMap<String, StructDef>,
    enums: BTreeMap<String, EnumDef>,
    functions: BTreeMap<String, FnDef>,
    traits: BTreeMap<String, TraitDef>,
}

/// One concrete struct definition: either declared non-generic or a
/// monomorphized generic instance.
#[derive(Clone)]
struct StructEntry {
    concrete_name: String,
    definition: StructDef,
    template: Option<String>,
    type_arguments: Vec<Ty>,
    /// Concrete region each of the template's lifetime parameters is bound
    /// to; empty for non-generic and type-only-generic instances.
    region_arguments: Vec<Region>,
    layout: Option<StructLayout>,
}

/// One concrete enum definition: either declared non-generic or a
/// monomorphized generic instance.
#[derive(Clone)]
struct EnumEntry {
    concrete_name: String,
    definition: EnumDef,
    template: Option<String>,
    type_arguments: Vec<Ty>,
    /// Concrete region each of the template's lifetime parameters is bound
    /// to; empty for non-generic and type-only-generic instances.
    region_arguments: Vec<Region>,
    layout: Option<EnumLayout>,
}

/// One concrete function waiting to be checked (non-generic or a
/// monomorphized generic instance).
struct PendingFunction {
    function: FnDef,
    type_params: BTreeMap<String, Ty>,
}

/// Type environment: module/name tables, generic templates, concrete aggregate
/// layouts, and the type table for arrays/references/slices.
struct TypeEnv {
    names: NameTables,
    templates: GenericTemplates,
    structs: Vec<StructEntry>,
    enums: Vec<EnumEntry>,
    type_table: Vec<Ty>,
    trait_keys: Vec<String>,
    struct_instances: BTreeMap<String, u32>,
    enum_instances: BTreeMap<String, u32>,
    instantiating: Vec<String>,
    /// Lifetime names in scope while resolving the current function
    /// signature or body, mapped to their interned [`Region::Named`] id.
    /// Empty outside function signatures/bodies.
    current_lifetimes: BTreeMap<String, u32>,
    /// Lifetime-parameter name to concrete [`Region`] bindings installed
    /// while resolving an aggregate instance's field types; empty outside
    /// [`TypeEnv::ensure_struct`] / [`TypeEnv::ensure_enum`] field
    /// resolution. Unlike `current_lifetimes` this maps to arbitrary
    /// regions (including `Static`, `Local`, and `Temp`).
    current_lifetime_regions: BTreeMap<String, Region>,
    /// Display name for each interned region id (index = id).
    region_names: Vec<String>,
    /// Region ids referenced by explicit `'name` lookups during the current
    /// signature resolution; used to reject unused lifetime parameters.
    used_regions: BTreeSet<u32>,
}

impl TypeEnv {
    /// Interns a fresh named region and returns its id.
    fn fresh_region(&mut self, name: &str) -> u32 {
        let id = self.region_names.len() as u32;
        self.region_names.push(String::from(name));
        id
    }

    /// Resolves an optional lifetime annotation on a reference or slice type
    /// to a [`Region`]. `None`, `'_`, and elided positions yield
    /// [`Region::Infer`]; `'static` yields [`Region::Static`]; a declared
    /// `'name` yields its interned [`Region::Named`] id.
    fn resolve_region(&mut self, lifetime: Option<&str>, span: Span) -> Result<Region, Diagnostic> {
        match lifetime {
            None | Some("_") => Ok(Region::Infer),
            Some("static") => Ok(Region::Static),
            Some(name) => {
                if let Some(&region) = self.current_lifetime_regions.get(name) {
                    if let Region::Named(id) = region {
                        self.used_regions.insert(id);
                    }
                    return Ok(region);
                }
                match self.current_lifetimes.get(name) {
                    Some(&id) => {
                        self.used_regions.insert(id);
                        Ok(Region::Named(id))
                    }
                    None => Err(Diagnostic::new(
                        format!("use of undeclared lifetime `'{name}`"),
                        span,
                    )),
                }
            }
        }
    }

    /// Prepares lifetime resolution for one signature: interns each declared
    /// lifetime parameter as a fresh region and installs the map as the
    /// current lifetimes. Returns the map for [`FnSig::lifetimes`]; pair with
    /// [`Self::finish_signature_lifetimes`].
    fn begin_signature_lifetimes(&mut self, lifetime_params: &[String]) -> BTreeMap<String, u32> {
        let mut lifetimes = BTreeMap::new();
        for name in lifetime_params {
            let id = self.fresh_region(name);
            lifetimes.insert(name.clone(), id);
        }
        self.current_lifetimes = lifetimes.clone();
        self.used_regions.clear();
        lifetimes
    }

    /// Validates that every declared lifetime parameter was referenced and
    /// restores the lifetime scope.
    fn finish_signature_lifetimes(
        &mut self,
        lifetimes: &BTreeMap<String, u32>,
        span: Span,
    ) -> Result<(), Diagnostic> {
        for (name, id) in lifetimes {
            if !self.used_regions.contains(id) {
                return Err(Diagnostic::new(
                    format!("lifetime parameter `'{name}` is never used"),
                    span,
                ));
            }
        }
        self.current_lifetimes.clear();
        self.used_regions.clear();
        Ok(())
    }

    /// Applies lifetime elision to a resolved signature. Every elided
    /// ([`Region::Infer`]) region in parameter position gets a fresh named
    /// region; an elided return region takes the `&self`/`&mut self`
    /// receiver's region when `has_self_receiver` is set, the single distinct
    /// input region when there is exactly one, and is an error otherwise.
    fn elide_lifetimes(
        &mut self,
        params: &mut [Ty],
        ret: &mut Ty,
        has_self_receiver: bool,
        span: Span,
    ) -> Result<(), Diagnostic> {
        for ty in params.iter_mut() {
            if let Some(region) = top_region_mut(ty)
                && *region == Region::Infer
            {
                let id = self.fresh_region("_");
                *region = Region::Named(id);
            }
        }
        let mut inputs: Vec<Region> = Vec::new();
        for ty in params.iter() {
            if let Some(region) = top_region(*ty)
                && matches!(region, Region::Named(_) | Region::Static)
                && !inputs.contains(&region)
            {
                inputs.push(region);
            }
        }
        let Some(region) = top_region_mut(ret) else {
            return Ok(());
        };
        if *region != Region::Infer {
            return Ok(());
        }
        let chosen = if has_self_receiver {
            top_region(params[0])
        } else if inputs.len() == 1 {
            Some(inputs[0])
        } else {
            None
        };
        match chosen {
            Some(chosen) => {
                *region = chosen;
                Ok(())
            }
            None => Err(Diagnostic::new(
                "missing lifetime specifier: cannot determine the return lifetime; annotate it explicitly (for example `-> &'a T`)",
                span,
            )),
        }
    }

    fn intern_trait_key(&mut self, trait_key: &str) -> u32 {
        if let Some(position) = self
            .trait_keys
            .iter()
            .position(|existing| existing == trait_key)
        {
            return position as u32;
        }
        let index = self.trait_keys.len() as u32;
        self.trait_keys.push(String::from(trait_key));
        index
    }

    fn struct_layout(&self, index: u32) -> &StructLayout {
        self.structs[index as usize]
            .layout
            .as_ref()
            .expect("struct layout is computed before use")
    }

    fn enum_layout(&self, index: u32) -> &EnumLayout {
        self.enums[index as usize]
            .layout
            .as_ref()
            .expect("enum layout is computed before use")
    }

    /// Resolves a type name to a concrete type, computing layouts on demand.
    fn ensure_type_name(&mut self, name: TypeName, span: Span) -> Result<Ty, Diagnostic> {
        match name {
            TypeName::Concrete(TypeRef::Struct(index)) => {
                self.ensure_struct(index as usize, span)?;
                Ok(Ty::Struct {
                    index,
                    words: self.struct_layout(index).total_words,
                })
            }
            TypeName::Concrete(TypeRef::Enum(index)) => {
                self.ensure_enum(index as usize, span)?;
                Ok(Ty::Enum {
                    index,
                    words: self.enum_layout(index).total_words(),
                })
            }
            TypeName::Generic(template) => {
                let (type_arity, lifetime_arity) = self
                    .templates
                    .structs
                    .get(&template)
                    .map(|definition| {
                        (
                            definition.type_params.len(),
                            definition.lifetime_params.len(),
                        )
                    })
                    .or_else(|| {
                        self.templates.enums.get(&template).map(|definition| {
                            (
                                definition.type_params.len(),
                                definition.lifetime_params.len(),
                            )
                        })
                    })
                    .unwrap_or((0, 0));
                let message = if lifetime_arity > 0 {
                    format!(
                        "generic type `{template}` requires {type_arity} type argument(s) and {lifetime_arity} lifetime argument(s)"
                    )
                } else {
                    format!("generic type `{template}` requires {type_arity} type argument(s)")
                };
                Err(Diagnostic::new(message, span))
            }
        }
    }

    /// Resolves a type expression. `parameters` maps in-scope generic type
    /// parameters (of the active generic definition/instance) to concrete or
    /// inferred types.
    fn resolve(
        &mut self,
        module: &str,
        type_expr: &TypeExpr,
        parameters: &BTreeMap<String, Ty>,
    ) -> Result<Ty, Diagnostic> {
        match &type_expr.kind {
            TypeExprKind::Named(name) => {
                if let Some(ty) = parameters.get(name) {
                    return Ok(*ty);
                }
                if let Some(ty) = Ty::from_primitive_name(name) {
                    return Ok(ty);
                }
                match self.names.resolve_type_path(module, name, type_expr.span)? {
                    Some(name) => self.ensure_type_name(name, type_expr.span),
                    None => Err(Diagnostic::new(
                        format!("unknown type `{name}`"),
                        type_expr.span,
                    )),
                }
            }
            TypeExprKind::Generic {
                path,
                lifetimes,
                arguments,
            } => {
                let resolved = self.names.resolve_type_path(module, path, type_expr.span)?;
                let template = match resolved {
                    Some(TypeName::Generic(template)) => template,
                    Some(TypeName::Concrete(_)) => {
                        return Err(Diagnostic::new(
                            format!("type `{path}` does not take type arguments"),
                            type_expr.span,
                        ));
                    }
                    None => {
                        return Err(Diagnostic::new(
                            format!("unknown type `{path}`"),
                            type_expr.span,
                        ));
                    }
                };
                let mut regions = Vec::with_capacity(lifetimes.len());
                for lifetime in lifetimes {
                    // `'_`/elided regions stay `Infer`: the instance accepts
                    // any region at use sites, like an elided lifetime.
                    regions.push(self.resolve_region(Some(lifetime), type_expr.span)?);
                }
                let mut type_arguments = Vec::with_capacity(arguments.len());
                for argument in arguments {
                    type_arguments.push(self.resolve(module, argument, parameters)?);
                }
                self.instantiate_type(&template, &type_arguments, &regions, type_expr.span)
            }
            TypeExprKind::Array { element, length } => {
                let element_ty = self.resolve(module, element, parameters)?;
                make_array_type(&mut self.type_table, element_ty, *length, type_expr.span)
            }
            TypeExprKind::Ref {
                mutable,
                lifetime,
                inner,
            } => {
                let inner_ty = self.resolve(module, inner, parameters)?;
                if inner_ty == Ty::Str {
                    if *mutable {
                        return Err(Diagnostic::new(
                            "mutable references to `str` are not supported",
                            type_expr.span,
                        ));
                    }
                    // `&str` is the same two-word string value as `str`.
                    return Ok(Ty::Str);
                }
                let region = self.resolve_region(lifetime.as_deref(), type_expr.span)?;
                make_ref_type(
                    &mut self.type_table,
                    inner_ty,
                    *mutable,
                    region,
                    type_expr.span,
                )
            }
            TypeExprKind::Slice {
                mutable,
                lifetime,
                element,
            } => {
                let element_ty = self.resolve(module, element, parameters)?;
                let region = self.resolve_region(lifetime.as_deref(), type_expr.span)?;
                make_slice_type(
                    &mut self.type_table,
                    element_ty,
                    *mutable,
                    region,
                    type_expr.span,
                )
            }
            TypeExprKind::DynRef {
                mutable,
                lifetime,
                path,
            } => {
                let Some(trait_key) =
                    self.names
                        .resolve_trait_path(module, path, type_expr.span)?
                else {
                    return Err(Diagnostic::new(
                        format!("unknown trait `{path}`"),
                        type_expr.span,
                    ));
                };
                if let Some(trait_def) = self.templates.traits.get(&trait_key) {
                    for method in &trait_def.methods {
                        match method.receiver {
                            Some(Receiver::Shared) | Some(Receiver::Mutable) => {}
                            Some(Receiver::Value) => {
                                return Err(Diagnostic::new(
                                    format!(
                                        "trait `{trait_key}` is not object-safe: method `{}` takes `self` by value",
                                        method.name
                                    ),
                                    type_expr.span,
                                ));
                            }
                            None => {
                                return Err(Diagnostic::new(
                                    format!(
                                        "trait `{trait_key}` is not object-safe: associated function `{}` has no receiver",
                                        method.name
                                    ),
                                    type_expr.span,
                                ));
                            }
                        }
                        if method.params.iter().any(|param| param.ty.mentions_self())
                            || method.ret.as_ref().is_some_and(|ret| ret.mentions_self())
                        {
                            return Err(Diagnostic::new(
                                format!(
                                    "trait `{trait_key}` is not object-safe: method `{}` uses `Self` in its parameters or return type",
                                    method.name
                                ),
                                type_expr.span,
                            ));
                        }
                    }
                } else {
                    return Err(Diagnostic::new(
                        format!("unknown trait `{path}`"),
                        type_expr.span,
                    ));
                }
                let trait_index = self.intern_trait_key(&trait_key);
                let region = self.resolve_region(lifetime.as_deref(), type_expr.span)?;
                Ok(Ty::Dyn {
                    trait_index,
                    mutable: *mutable,
                    region,
                })
            }
        }
    }

    /// Instantiates a generic struct or enum with concrete type and lifetime
    /// arguments, caching the concrete layout under a name that includes
    /// both (`Template<'a, Arg1, ...>`). `regions` binds the template's
    /// lifetime parameters positionally.
    fn instantiate_type(
        &mut self,
        template: &str,
        arguments: &[Ty],
        regions: &[Region],
        span: Span,
    ) -> Result<Ty, Diagnostic> {
        let Some(&(kind, _public)) = self.names.generic_types.get(template) else {
            return Err(Diagnostic::new(
                format!("unknown generic type `{template}`"),
                span,
            ));
        };
        let mut argument_names = String::new();
        for (index, region) in regions.iter().enumerate() {
            if index > 0 {
                argument_names.push_str(", ");
            }
            argument_names.push_str(&region_key(*region));
        }
        if !regions.is_empty() && !arguments.is_empty() {
            argument_names.push_str(", ");
        }
        argument_names.push_str(&self.type_arguments_name(arguments));
        let concrete_name = format!("{template}<{argument_names}>");
        match kind {
            GenericTypeKind::Struct => {
                let template_def = &self.templates.structs[template];
                let expected = template_def.type_params.len();
                if arguments.len() != expected {
                    return Err(Diagnostic::new(
                        format!(
                            "generic type `{template}` expects {expected} type argument(s) but {} were supplied",
                            arguments.len()
                        ),
                        span,
                    ));
                }
                let expected_regions = template_def.lifetime_params.len();
                if regions.len() != expected_regions {
                    return Err(Diagnostic::new(
                        format!(
                            "generic type `{template}` expects {expected_regions} lifetime argument(s) but {} were supplied",
                            regions.len()
                        ),
                        span,
                    ));
                }
                if let Some(&index) = self.struct_instances.get(&concrete_name) {
                    self.ensure_struct(index as usize, span)?;
                    return Ok(Ty::Struct {
                        index,
                        words: self.struct_layout(index).total_words,
                    });
                }
                let definition = self.templates.structs[template].clone();
                let index = self.structs.len() as u32;
                self.structs.push(StructEntry {
                    concrete_name: concrete_name.clone(),
                    definition,
                    template: Some(String::from(template)),
                    type_arguments: arguments.to_vec(),
                    region_arguments: regions.to_vec(),
                    layout: None,
                });
                self.struct_instances.insert(concrete_name, index);
                self.ensure_struct(index as usize, span)?;
                Ok(Ty::Struct {
                    index,
                    words: self.struct_layout(index).total_words,
                })
            }
            GenericTypeKind::Enum => {
                let template_def = &self.templates.enums[template];
                let expected = template_def.type_params.len();
                if arguments.len() != expected {
                    return Err(Diagnostic::new(
                        format!(
                            "generic type `{template}` expects {expected} type argument(s) but {} were supplied",
                            arguments.len()
                        ),
                        span,
                    ));
                }
                let expected_regions = template_def.lifetime_params.len();
                if regions.len() != expected_regions {
                    return Err(Diagnostic::new(
                        format!(
                            "generic type `{template}` expects {expected_regions} lifetime argument(s) but {} were supplied",
                            regions.len()
                        ),
                        span,
                    ));
                }
                if let Some(&index) = self.enum_instances.get(&concrete_name) {
                    self.ensure_enum(index as usize, span)?;
                    return Ok(Ty::Enum {
                        index,
                        words: self.enum_layout(index).total_words(),
                    });
                }
                let definition = self.templates.enums[template].clone();
                let index = self.enums.len() as u32;
                self.enums.push(EnumEntry {
                    concrete_name: concrete_name.clone(),
                    definition,
                    template: Some(String::from(template)),
                    type_arguments: arguments.to_vec(),
                    region_arguments: regions.to_vec(),
                    layout: None,
                });
                self.enum_instances.insert(concrete_name, index);
                self.ensure_enum(index as usize, span)?;
                Ok(Ty::Enum {
                    index,
                    words: self.enum_layout(index).total_words(),
                })
            }
        }
    }

    fn type_arguments_name(&self, arguments: &[Ty]) -> String {
        let mut text = String::new();
        for (index, argument) in arguments.iter().enumerate() {
            if index > 0 {
                text.push_str(", ");
            }
            text.push_str(&self.type_name(*argument));
        }
        text
    }

    /// Computes a struct layout if it has not been computed yet, resolving
    /// field types (including nested generic instantiations) with the
    /// entry's type arguments substituted for its type parameters.
    fn ensure_struct(&mut self, index: usize, span: Span) -> Result<(), Diagnostic> {
        if self.structs[index].layout.is_some() {
            return Ok(());
        }
        // Aggregate fields cannot declare lifetimes yet, so field types are
        // resolved without the caller's signature lifetimes: `'a` in a field
        // is undeclared rather than silently bound to an unrelated lifetime.
        let saved_lifetimes = core::mem::take(&mut self.current_lifetimes);
        let result = self.ensure_struct_inner(index, span);
        self.current_lifetimes = saved_lifetimes;
        result
    }

    fn ensure_struct_inner(&mut self, index: usize, span: Span) -> Result<(), Diagnostic> {
        if self.structs[index].layout.is_some() {
            return Ok(());
        }
        let concrete_name = self.structs[index].concrete_name.clone();
        if self
            .instantiating
            .iter()
            .any(|active| active == &concrete_name)
            || self.instantiating.len() >= 32
        {
            return Err(Diagnostic::new(
                format!("recursive type `{concrete_name}` is not supported"),
                span,
            ));
        }
        self.instantiating.push(concrete_name.clone());
        let definition = self.structs[index].definition.clone();
        let type_arguments = self.structs[index].type_arguments.clone();
        let template = self.structs[index].template.clone();
        let parameters: BTreeMap<String, Ty> = definition
            .type_params
            .iter()
            .map(|param| param.name.clone())
            .zip(type_arguments.iter().copied())
            .collect();
        // Bind the template's lifetime parameters to this instance's
        // concrete regions so `'a` in field types resolves per-instance.
        let region_arguments = self.structs[index].region_arguments.clone();
        let saved_regions = core::mem::replace(
            &mut self.current_lifetime_regions,
            definition
                .lifetime_params
                .iter()
                .cloned()
                .zip(region_arguments.iter().copied())
                .collect(),
        );
        let mut fields = Vec::with_capacity(definition.fields.len());
        let mut word_offset = 0usize;
        for field in &definition.fields {
            let field_ty = self.resolve(&definition.module, &field.ty, &parameters)?;
            if matches!(field_ty, Ty::Unit | Ty::Never) {
                return Err(Diagnostic::new(
                    format!(
                        "struct field `{}` cannot have type `{}`",
                        field.name,
                        self.type_name(field_ty)
                    ),
                    field.ty.span,
                ));
            }
            fields.push(StructField {
                name: field.name.clone(),
                public: field.public,
                ty: field_ty,
                word_offset,
            });
            word_offset += field_ty.words();
        }
        let total_words = word_offset;
        if total_words > MAX_RETURN_WORDS {
            return Err(Diagnostic::new(
                format!(
                    "struct `{concrete_name}` occupies {total_words} words; rustz supports at most {MAX_RETURN_WORDS}"
                ),
                definition.name_span,
            ));
        }
        self.instantiating.pop();
        self.structs[index].layout = Some(StructLayout {
            name: concrete_name,
            module: definition.module.clone(),
            template,
            type_arguments,
            fields,
            total_words,
        });
        // Diagnostics abort the whole analysis, so only the success path
        // needs to restore the caller's region bindings.
        self.current_lifetime_regions = saved_regions;
        Ok(())
    }

    /// Computes an enum layout if it has not been computed yet.
    fn ensure_enum(&mut self, index: usize, span: Span) -> Result<(), Diagnostic> {
        if self.enums[index].layout.is_some() {
            return Ok(());
        }
        // See `ensure_struct`: enum payloads resolve without the caller's
        // signature lifetimes.
        let saved_lifetimes = core::mem::take(&mut self.current_lifetimes);
        let result = self.ensure_enum_inner(index, span);
        self.current_lifetimes = saved_lifetimes;
        result
    }

    fn ensure_enum_inner(&mut self, index: usize, span: Span) -> Result<(), Diagnostic> {
        if self.enums[index].layout.is_some() {
            return Ok(());
        }
        let concrete_name = self.enums[index].concrete_name.clone();
        if self
            .instantiating
            .iter()
            .any(|active| active == &concrete_name)
            || self.instantiating.len() >= 32
        {
            return Err(Diagnostic::new(
                format!("recursive type `{concrete_name}` is not supported"),
                span,
            ));
        }
        self.instantiating.push(concrete_name.clone());
        let definition = self.enums[index].definition.clone();
        let type_arguments = self.enums[index].type_arguments.clone();
        let template = self.enums[index].template.clone();
        let parameters: BTreeMap<String, Ty> = definition
            .type_params
            .iter()
            .map(|param| param.name.clone())
            .zip(type_arguments.iter().copied())
            .collect();
        // Bind the template's lifetime parameters to this instance's
        // concrete regions so `'a` in payload types resolves per-instance.
        let region_arguments = self.enums[index].region_arguments.clone();
        let saved_regions = core::mem::replace(
            &mut self.current_lifetime_regions,
            definition
                .lifetime_params
                .iter()
                .cloned()
                .zip(region_arguments.iter().copied())
                .collect(),
        );
        let mut variants = Vec::with_capacity(definition.variants.len());
        let mut max_payload_words = 0usize;
        for variant in &definition.variants {
            let mut fields = Vec::with_capacity(variant.fields.len());
            let mut field_offsets = Vec::with_capacity(variant.fields.len());
            let mut payload_offset = 0usize;
            for field_ty_expr in &variant.fields {
                let field_ty = self.resolve(&definition.module, field_ty_expr, &parameters)?;
                if matches!(field_ty, Ty::Unit | Ty::Never) {
                    return Err(Diagnostic::new(
                        format!(
                            "payload of `{concrete_name}::{}` cannot have type `{}`",
                            variant.name,
                            self.type_name(field_ty)
                        ),
                        field_ty_expr.span,
                    ));
                }
                fields.push(field_ty);
                field_offsets.push(1 + payload_offset);
                payload_offset += field_ty.words();
            }
            if payload_offset > max_payload_words {
                max_payload_words = payload_offset;
            }
            variants.push(EnumVariant {
                name: variant.name.clone(),
                fields,
                field_offsets,
            });
        }
        let total_words = 1 + max_payload_words;
        if total_words > MAX_RETURN_WORDS {
            return Err(Diagnostic::new(
                format!(
                    "enum `{concrete_name}` occupies {total_words} words; rustz supports at most {MAX_RETURN_WORDS}"
                ),
                definition.name_span,
            ));
        }
        self.instantiating.pop();
        self.enums[index].layout = Some(EnumLayout {
            name: concrete_name,
            template,
            type_arguments,
            variants,
            max_payload_words,
        });
        self.current_lifetime_regions = saved_regions;
        Ok(())
    }

    /// Renders a region for diagnostics: named regions show their `'name`,
    /// `'static` shows explicitly, and internal regions (`Local`, `Temp`,
    /// `Infer`, elided `'_`) render as nothing.
    fn region_name(&self, region: Region) -> String {
        match region {
            Region::Static => String::from("'static "),
            Region::Named(id) => {
                let name = &self.region_names[id as usize];
                if name == "_" {
                    String::new()
                } else {
                    format!("'{name} ")
                }
            }
            Region::Local | Region::Infer | Region::Temp => String::new(),
        }
    }

    /// Human-readable type name for diagnostics, including struct, enum,
    /// array, reference, and slice names.
    fn type_name(&self, ty: Ty) -> String {
        match ty {
            Ty::Struct { index, .. } => self.structs[index as usize].concrete_name.clone(),
            Ty::Enum { index, .. } => self.enums[index as usize].concrete_name.clone(),
            Ty::Array {
                element, length, ..
            } => format!(
                "[{}; {length}]",
                self.type_name(self.type_table[element as usize])
            ),
            Ty::Ref {
                inner,
                mutable,
                region,
                ..
            } => format!(
                "&{}{}{}",
                self.region_name(region),
                if mutable { "mut " } else { "" },
                self.type_name(self.type_table[inner as usize])
            ),
            Ty::Slice {
                element,
                mutable,
                region,
                ..
            } => format!(
                "&{}{}[{}]",
                self.region_name(region),
                if mutable { "mut " } else { "" },
                self.type_name(self.type_table[element as usize])
            ),
            Ty::Dyn {
                trait_index,
                mutable,
                region,
            } => format!(
                "&{}{}dyn {}",
                self.region_name(region),
                if mutable { "mut " } else { "" },
                self.trait_keys[trait_index as usize]
            ),
            _ => String::from(ty.name()),
        }
    }
}

impl crate::const_eval::ConstTypes for TypeEnv {
    fn struct_layout(&self, index: u32) -> &StructLayout {
        self.struct_layout(index)
    }

    fn enum_layout(&self, index: u32) -> &EnumLayout {
        self.enum_layout(index)
    }
}

/// Builds the type environment: name tables + resolved imports + concrete
/// entries for non-generic structs/enums, then computes their layouts.
fn build_type_env(program: &Program, templates: GenericTemplates) -> Result<TypeEnv, Diagnostic> {
    let mut names = NameTables::build(program)?;
    NameTables::resolve_imports(program, &mut names)?;
    let mut structs = Vec::new();
    for definition in &program.structs {
        if definition.type_params.is_empty() && definition.lifetime_params.is_empty() {
            structs.push(StructEntry {
                concrete_name: qualified_name(&definition.module, &definition.name),
                definition: definition.clone(),
                template: None,
                type_arguments: Vec::new(),
                region_arguments: Vec::new(),
                layout: None,
            });
        }
    }
    let mut enums = Vec::new();
    for definition in &program.enums {
        if definition.type_params.is_empty() && definition.lifetime_params.is_empty() {
            enums.push(EnumEntry {
                concrete_name: qualified_name(&definition.module, &definition.name),
                definition: definition.clone(),
                template: None,
                type_arguments: Vec::new(),
                region_arguments: Vec::new(),
                layout: None,
            });
        }
    }
    let mut env = TypeEnv {
        names,
        templates,
        structs,
        enums,
        type_table: Vec::new(),
        trait_keys: Vec::new(),
        struct_instances: BTreeMap::new(),
        enum_instances: BTreeMap::new(),
        instantiating: Vec::new(),
        current_lifetimes: BTreeMap::new(),
        current_lifetime_regions: BTreeMap::new(),
        region_names: Vec::new(),
        used_regions: BTreeSet::new(),
    };
    for index in 0..env.structs.len() {
        let span = env.structs[index].definition.name_span;
        env.ensure_struct(index, span)?;
    }
    for index in 0..env.enums.len() {
        let span = env.enums[index].definition.name_span;
        env.ensure_enum(index, span)?;
    }
    Ok(env)
}

/// Collects every lifetime name referenced by a type expression: explicit
/// `'name` annotations on references/slices/dyn refs and lifetime arguments
/// on generic paths.
fn type_expr_lifetime_names(type_expr: &TypeExpr, names: &mut BTreeSet<String>) {
    match &type_expr.kind {
        TypeExprKind::Named(_) => {}
        TypeExprKind::Generic {
            lifetimes,
            arguments,
            ..
        } => {
            names.extend(lifetimes.iter().cloned());
            for argument in arguments {
                type_expr_lifetime_names(argument, names);
            }
        }
        TypeExprKind::Array { element, .. } => {
            type_expr_lifetime_names(element, names);
        }
        TypeExprKind::Ref {
            inner, lifetime, ..
        } => {
            if let Some(name) = lifetime {
                names.insert(name.clone());
            }
            type_expr_lifetime_names(inner, names);
        }
        TypeExprKind::Slice {
            element, lifetime, ..
        } => {
            if let Some(name) = lifetime {
                names.insert(name.clone());
            }
            type_expr_lifetime_names(element, names);
        }
        TypeExprKind::DynRef { lifetime, .. } => {
            if let Some(name) = lifetime {
                names.insert(name.clone());
            }
        }
    }
}

/// Whether a parameter `TypeExpr` is a top-level mutable borrow
/// (`&mut T`, `&mut [T]`, `&mut dyn Trait`); call sites use it to decide
/// implicit reborrowing when the resolved parameter type is not yet
/// available (generic inference defers region-carrying parameters).
fn type_expr_mut_borrow_top(type_expr: &TypeExpr) -> bool {
    match &type_expr.kind {
        TypeExprKind::Ref { mutable, .. }
        | TypeExprKind::Slice { mutable, .. }
        | TypeExprKind::DynRef { mutable, .. } => *mutable,
        _ => false,
    }
}

/// Whether `type_expr` mentions any of `lifetime_params` — used to keep
/// template lifetime parameters out of type-resolution paths that would
/// otherwise report them as undeclared; region binding happens structurally
/// at the call site instead.
fn type_expr_mentions_lifetime_params(type_expr: &TypeExpr, lifetime_params: &[String]) -> bool {
    if lifetime_params.is_empty() {
        return false;
    }
    let mut names = BTreeSet::new();
    type_expr_lifetime_names(type_expr, &mut names);
    names.iter().any(|name| lifetime_params.contains(name))
}

/// Validates an aggregate's declared lifetime parameters: every lifetime a
/// field or payload type mentions must be declared, and every declared
/// lifetime must be used (mirroring the function-signature rules).
fn validate_lifetime_params<'a>(
    lifetime_params: &[String],
    fields: impl Iterator<Item = (&'a TypeExpr, Span)>,
    span: Span,
) -> Result<(), Diagnostic> {
    if lifetime_params.is_empty() {
        return Ok(());
    }
    let mut used: BTreeSet<String> = BTreeSet::new();
    for (ty, ty_span) in fields {
        let mut names = BTreeSet::new();
        type_expr_lifetime_names(ty, &mut names);
        for name in &names {
            if name != "static" && name != "_" && !lifetime_params.contains(name) {
                return Err(Diagnostic::new(
                    format!("use of undeclared lifetime `'{name}`"),
                    ty_span,
                ));
            }
            if lifetime_params.contains(name) {
                used.insert(name.clone());
            }
        }
    }
    for name in lifetime_params {
        if !used.contains(name) {
            return Err(Diagnostic::new(
                format!("lifetime parameter `'{name}` is never used"),
                span,
            ));
        }
    }
    Ok(())
}

/// Validates `program` and collects the facts code generation depends on.
/// Every expression's `ty` field is filled in on success. Generic functions
/// are monomorphized on demand: each concrete call or type use creates a
/// concrete instance that is checked like ordinary code.
pub fn analyze(program: &mut Program) -> Result<Analysis, Diagnostic> {
    let mut templates = GenericTemplates::default();
    for definition in &program.structs {
        if !definition.type_params.is_empty() || !definition.lifetime_params.is_empty() {
            validate_lifetime_params(
                &definition.lifetime_params,
                definition
                    .fields
                    .iter()
                    .map(|field| (&field.ty, field.name_span)),
                definition.name_span,
            )?;
            templates.structs.insert(
                qualified_name(&definition.module, &definition.name),
                definition.clone(),
            );
        }
    }
    for definition in &program.enums {
        if !definition.type_params.is_empty() || !definition.lifetime_params.is_empty() {
            validate_lifetime_params(
                &definition.lifetime_params,
                definition
                    .variants
                    .iter()
                    .flat_map(|variant| variant.fields.iter().map(|ty| (ty, variant.name_span))),
                definition.name_span,
            )?;
            templates.enums.insert(
                qualified_name(&definition.module, &definition.name),
                definition.clone(),
            );
        }
    }
    for function in &program.functions {
        if !function.type_params.is_empty() {
            templates.functions.insert(
                qualified_name(&function.module, &function.name),
                function.clone(),
            );
        }
    }
    for definition in &program.traits {
        templates.traits.insert(
            qualified_name(&definition.module, &definition.name),
            definition.clone(),
        );
    }
    let mut env = build_type_env(program, templates)?;

    let mut signatures = BTreeMap::new();
    let mut pending_functions: alloc::collections::VecDeque<PendingFunction> =
        alloc::collections::VecDeque::new();
    let empty_params: BTreeMap<String, Ty> = BTreeMap::new();
    let source_functions = core::mem::take(&mut program.functions);
    for function in source_functions {
        if !function.type_params.is_empty() {
            continue;
        }
        let lifetimes = env.begin_signature_lifetimes(&function.lifetime_params);
        let mut params = Vec::with_capacity(function.params.len());
        for param in &function.params {
            let ty = env.resolve(&function.module, &param.ty, &empty_params)?;
            if ty == Ty::Never {
                return Err(Diagnostic::new(
                    "the never type `!` cannot be used as a parameter type",
                    param.ty.span,
                ));
            }
            params.push(ty);
        }
        let mut ret = match &function.ret {
            Some(ty) => env.resolve(&function.module, ty, &empty_params)?,
            None => Ty::Unit,
        };
        env.elide_lifetimes(&mut params, &mut ret, false, function.name_span)?;
        env.finish_signature_lifetimes(&lifetimes, function.name_span)?;
        let signature = FnSig {
            params,
            ret,
            lifetimes,
        };
        if signature.argument_words() > MAX_ARGUMENT_WORDS {
            return Err(Diagnostic::new(
                format!(
                    "`{}` takes {} argument words; rustz supports at most {MAX_ARGUMENT_WORDS} (passed in registers)",
                    function.name,
                    signature.argument_words(),
                ),
                function.name_span,
            ));
        }
        signatures.insert(qualified_name(&function.module, &function.name), signature);
        pending_functions.push_back(PendingFunction {
            function,
            type_params: empty_params.clone(),
        });
    }

    let mut checker = Checker {
        signatures,
        items: BTreeMap::new(),
        env,
        current_module: String::new(),
        current_type_params: BTreeMap::new(),
        pending_functions,
        trait_impls: Vec::new(),
        method_entries: Vec::new(),
        generic_impls: Vec::new(),
        dyn_vtables: BTreeMap::new(),
        current_ret: Ty::Unit,
        loop_stack: Vec::new(),
        scopes: Vec::new(),
        loans: Vec::new(),
        next_var_id: 0,
        last_uses: BTreeMap::new(),
        stmt_seq: 0,
        moved_places: BTreeSet::new(),
        place_depth: 0,
        assign_target_depth: 0,
    };

    let mut item_order = Vec::new();
    checker.validate_traits(&program.traits)?;
    checker.validate_function_bounds()?;
    checker.register_impls(&program.impls)?;
    // Declare every item's type before checking any initializer so items may
    // reference declarations that appear later in the program. Initializers
    // are checked and evaluated afterwards in dependency order.
    for item in &program.items {
        checker.declare_item(item)?;
        item_order.push(qualified_name(&item.module, &item.name));
    }
    let evaluation_order = checker.item_evaluation_order(&program.items)?;
    for index in evaluation_order {
        checker.evaluate_item(&mut program.items[index])?;
    }

    // Check every concrete function, including monomorphized instances that
    // checking queues along the way.
    let mut checked_functions = Vec::new();
    while let Some(mut pending) = checker.pending_functions.pop_front() {
        checker.current_type_params = pending.type_params;
        checker.check_function(&mut pending.function)?;
        checked_functions.push(pending.function);
    }

    let main = checked_functions
        .iter()
        .find(|function| function.module.is_empty() && function.name == "main");
    let Some(main) = main else {
        if checker.items.contains_key("main") {
            return Err(Diagnostic::without_span(
                "`main` must be a function, not a `const` or `static`",
            ));
        }
        return Err(Diagnostic::without_span(
            "no entry point: define `fn main()`",
        ));
    };
    let main_signature_ret = checker.signatures["main"].ret;
    if !checker.signatures["main"].params.is_empty() {
        return Err(Diagnostic::new(
            "`main` must not take parameters in rustz 0.1",
            main.name_span,
        ));
    }
    if !matches!(
        main_signature_ret,
        Ty::Unit | Ty::Int(IntType::I64) | Ty::Never
    ) {
        return Err(Diagnostic::new(
            format!(
                "`main` must return `()`, `i64`, or `!`, found `{}`",
                checker.env.type_name(main_signature_ret)
            ),
            main.name_span,
        ));
    }

    program.functions = checked_functions;
    let Checker {
        signatures,
        items,
        env,
        dyn_vtables,
        ..
    } = checker;
    Ok(Analysis {
        signatures,
        items,
        item_order,
        structs: env
            .structs
            .into_iter()
            .map(|entry| entry.layout.expect("struct layout computed"))
            .collect(),
        enums: env
            .enums
            .into_iter()
            .map(|entry| entry.layout.expect("enum layout computed"))
            .collect(),
        type_table: env.type_table,
        dyn_vtables,
        main_ret: main_signature_ret,
    })
}

#[derive(Clone, Copy)]
struct Var {
    ty: Ty,
    mutable: bool,
    /// Unique binding id used by borrow checking to distinguish shadowed
    /// locals that share a name.
    id: u32,
}

/// Root place a borrow loan is attached to. Loans are tracked per root
/// binding/item rather than per field path, which is deliberately
/// conservative: borrowing `s.a` conflicts with any use of `s`.
#[derive(Clone, PartialEq, Eq)]
enum LoanRoot {
    /// Local binding, identified by its unique [`Var::id`].
    Local(u32),
    /// Module-level item (const/static) by canonical name.
    Item(String),
}

/// How long a borrow loan lives. `Statement` loans model temporary borrows
/// consumed within one statement (call arguments, method receivers); `Scope`
/// loans model borrows stored in a binding or assignment and live until the
/// binding's scope ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LoanRegion {
    Statement,
    Scope,
}

#[derive(Clone)]
struct Loan {
    root: LoanRoot,
    mutable: bool,
    region: LoanRegion,
    /// `scopes.len()` at which the loan expires; statement loans additionally
    /// expire at the end of the statement that created them.
    depth: usize,
    /// Binding name that stored this borrow (the `let`/assignment target),
    /// when known. Scope loans expire after the holder's last use.
    holder: Option<String>,
    /// Statement sequence number at which the loan was created.
    seq: u64,
}

/// Records the current statement sequence number of every variable read in
/// `expr`. Sequence numbers are shared with [`Checker::check_block`], which
/// increments the counter once per statement in check order; `match` arm
/// blocks receive their own sequence numbers here in arm order.
fn scan_expr_uses(expr: &Expr, seq: &mut u64, uses: &mut BTreeMap<String, u64>) {
    fn record(name: &str, seq: u64, uses: &mut BTreeMap<String, u64>) {
        uses.entry(String::from(name))
            .and_modify(|last| *last = (*last).max(seq))
            .or_insert(seq);
    }
    match &expr.kind {
        ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::Str(_) => {}
        ExprKind::Var(name) => record(name, *seq, uses),
        ExprKind::Call { args, .. } | ExprKind::EnumValue { args, .. } => {
            for arg in args {
                scan_expr_uses(arg, seq, uses);
            }
        }
        ExprKind::Unary { operand, .. } => scan_expr_uses(operand, seq, uses),
        ExprKind::Binary { lhs, rhs, .. } => {
            scan_expr_uses(lhs, seq, uses);
            scan_expr_uses(rhs, seq, uses);
        }
        ExprKind::Cast { expr, .. } | ExprKind::Field { base: expr, .. } => {
            scan_expr_uses(expr, seq, uses)
        }
        ExprKind::StructLiteral { fields, .. } => {
            for field in fields {
                scan_expr_uses(&field.value, seq, uses);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            scan_expr_uses(scrutinee, seq, uses);
            for arm in arms {
                match &arm.body {
                    MatchBody::Expr(body) => scan_expr_uses(body, seq, uses),
                    MatchBody::Block(block) => scan_block_uses(block, seq, uses),
                }
            }
        }
        ExprKind::ArrayLiteral { elements } => {
            for element in elements {
                scan_expr_uses(element, seq, uses);
            }
        }
        ExprKind::ArrayRepeat { value, .. } => scan_expr_uses(value, seq, uses),
        ExprKind::Index { base, index } => {
            scan_expr_uses(base, seq, uses);
            scan_expr_uses(index, seq, uses);
        }
        ExprKind::Ref { expr, .. } | ExprKind::Deref { expr } | ExprKind::Len { base: expr } => {
            scan_expr_uses(expr, seq, uses)
        }
        ExprKind::MethodCall { receiver, args, .. } | ExprKind::DynCall { receiver, args, .. } => {
            scan_expr_uses(receiver, seq, uses);
            for arg in args {
                scan_expr_uses(arg, seq, uses);
            }
        }
    }
}

/// Assigns sequence numbers and records reads for every statement in `block`,
/// mirroring the order `check_statement` visits header expressions and nested
/// blocks.
fn scan_block_uses(block: &Block, seq: &mut u64, uses: &mut BTreeMap<String, u64>) {
    for statement in &block.statements {
        *seq += 1;
        match statement {
            Stmt::Let { init, .. } => scan_expr_uses(init, seq, uses),
            Stmt::Assign { target, value } => {
                scan_expr_uses(target, seq, uses);
                scan_expr_uses(value, seq, uses);
            }
            Stmt::If {
                condition,
                then_block,
                else_block,
            } => {
                scan_expr_uses(condition, seq, uses);
                scan_block_uses(then_block, seq, uses);
                if let Some(block) = else_block {
                    scan_block_uses(block, seq, uses);
                }
            }
            Stmt::IfLet {
                scrutinee,
                then_block,
                else_block,
                ..
            } => {
                scan_expr_uses(scrutinee, seq, uses);
                scan_block_uses(then_block, seq, uses);
                if let Some(block) = else_block {
                    scan_block_uses(block, seq, uses);
                }
            }
            Stmt::While { condition, body } => {
                scan_expr_uses(condition, seq, uses);
                scan_block_uses(body, seq, uses);
            }
            Stmt::WhileLet {
                scrutinee, body, ..
            } => {
                scan_expr_uses(scrutinee, seq, uses);
                scan_block_uses(body, seq, uses);
            }
            Stmt::For {
                start, end, body, ..
            } => {
                scan_expr_uses(start, seq, uses);
                scan_expr_uses(end, seq, uses);
                scan_block_uses(body, seq, uses);
            }
            Stmt::Loop { body } => scan_block_uses(body, seq, uses),
            Stmt::Break { .. } | Stmt::Continue { .. } => {}
            Stmt::Return { value, .. } => {
                if let Some(value) = value {
                    scan_expr_uses(value, seq, uses);
                }
            }
            Stmt::Expr { expr } => scan_expr_uses(expr, seq, uses),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Flow {
    /// Control can reach the end of the block.
    FallsThrough,
    /// The block always returns, breaks, continues, or diverges.
    Diverges,
}

/// Why a place cannot be written through.
#[derive(Clone)]
enum PlaceMutabilityError {
    ImmutableVariable(String),
    ImmutableItem(String, String),
    ImmutableReference,
    ImmutableSlice,
    NotPlace,
}

/// One registered trait implementation `impl Trait for Type`.
#[derive(Clone)]
struct TraitImplEntry {
    trait_key: String,
    target: Ty,
}

/// One registered method implementation (trait method or inherent method).
#[derive(Clone)]
struct MethodEntry {
    target: Ty,
    trait_key: Option<String>,
    method: String,
    function_key: String,
    receiver: Option<Receiver>,
}

/// A generic `impl<T, ...> Target { ... }` template, monomorphized on demand
/// when a method or associated function is used on a concrete type.
#[derive(Clone)]
struct GenericImplTemplate {
    module: String,
    type_params: Vec<TypeParam>,
    target: TypeExpr,
    trait_info: Option<(String, TraitDef)>,
    methods: Vec<ImplMethod>,
}

struct Checker {
    signatures: BTreeMap<String, FnSig>,
    items: BTreeMap<String, ItemInfo>,
    env: TypeEnv,
    current_module: String,
    current_type_params: BTreeMap<String, Ty>,
    pending_functions: alloc::collections::VecDeque<PendingFunction>,
    trait_impls: Vec<TraitImplEntry>,
    method_entries: Vec<MethodEntry>,
    generic_impls: Vec<GenericImplTemplate>,
    dyn_vtables: BTreeMap<(u32, Ty), Vec<String>>,
    current_ret: Ty,
    /// One flag per enclosing loop: whether a `break` for that loop was seen.
    loop_stack: Vec<bool>,
    scopes: Vec<BTreeMap<String, Var>>,
    /// Live borrow loans for the current function, checked against place
    /// roots (see [`LoanRoot`]).
    loans: Vec<Loan>,
    /// Next unique [`Var::id`]; monotonically increasing across functions.
    next_var_id: u32,
    /// Last statement sequence number at which each name is read, collected
    /// by a pre-pass over the function body; drives last-use expiry of
    /// scope-region loans. Keyed by name only, so shadowed bindings share an
    /// entry — an over-approximation that only ever lengthens loans.
    last_uses: BTreeMap<String, u64>,
    /// Sequence number of the statement currently being checked.
    stmt_seq: u64,
    /// Place expressions whose non-`Copy` value has been moved out for the
    /// current function. A place key is the root binding id plus the
    /// projection path (auto-derefs, field names, indexing, dereferences)
    /// taken to reach it; moved places conflict with reads of the same
    /// place, any place containing it, and any place inside it.
    moved_places: BTreeSet<PlaceKey>,
    /// Nesting depth of place-expression context: dereference operands,
    /// field/index bases, reference operands, and `.len()` receivers are
    /// places, so reading a mutable reference there borrows or reborrows it
    /// rather than moving it.
    place_depth: u32,
    /// Nesting depth of assignment-target context: the target of `=` is
    /// written, not read, so move tracking is suppressed while it is checked
    /// (reinitialization clears moved marks afterwards instead).
    assign_target_depth: u32,
}

/// One projection step in a [`PlaceKey`]: a field access, an index, or a
/// dereference. Field auto-derefs through references are recorded as
/// `Deref` steps so `r.f` and `(*r).f` name the same place.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum PlaceStep {
    Field(String),
    Index,
    Deref,
}

/// The identity of a place expression for move tracking: the root local
/// binding (`id` for precision across shadowing, `name` for diagnostics and
/// loan re-holding) plus the projection path from that root.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PlaceKey {
    id: u32,
    name: String,
    steps: Vec<PlaceStep>,
}

/// Whether two place keys can refer to overlapping storage: same root
/// binding and one projection path is a prefix of the other. Sibling fields
/// (`h.a` vs `h.b`) do not conflict. Used for value-position reads, where
/// consuming an ancestor also consumes every moved descendant.
fn place_keys_conflict(moved: &PlaceKey, read: &PlaceKey) -> bool {
    moved.id == read.id
        && (moved.steps.starts_with(&read.steps) || read.steps.starts_with(&moved.steps))
}

/// Whether `read` navigates through or borrows `moved`: same root and the
/// read path extends the moved path (the read is the moved place or lies
/// inside it). Used for place-context uses (field/index bases, dereference
/// and reference operands, reborrow arguments), where reading an ancestor
/// to reach a sibling subtree is not a use of the moved place.
fn place_key_within(moved: &PlaceKey, read: &PlaceKey) -> bool {
    moved.id == read.id && read.steps.starts_with(&moved.steps)
}

/// Renders a place key for diagnostics: `h.field`, `a[i]`, `*p`.
fn place_key_display(key: &PlaceKey) -> String {
    let mut text = key.name.clone();
    for step in &key.steps {
        match step {
            PlaceStep::Field(field) => {
                text.push('.');
                text.push_str(field);
            }
            PlaceStep::Index => text.push_str("[i]"),
            PlaceStep::Deref => text = format!("*{text}"),
        }
    }
    text
}

impl Checker {
    fn resolve_type(&mut self, type_expr: &TypeExpr) -> Result<Ty, Diagnostic> {
        let parameters = self.current_type_params.clone();
        self.env
            .resolve(&self.current_module, type_expr, &parameters)
    }

    /// Human-readable type name for diagnostics, including struct, enum, and
    /// array names.
    fn type_name(&self, ty: Ty) -> String {
        self.env.type_name(ty)
    }

    /// Rejects scrutinee types that patterns cannot inspect.
    fn ensure_matchable(&self, ty: Ty, span: Span) -> Result<(), Diagnostic> {
        if matches!(
            ty,
            Ty::Bool | Ty::Int(_) | Ty::Enum { .. } | Ty::Struct { .. } | Ty::Array { .. }
        ) {
            Ok(())
        } else {
            Err(Diagnostic::new(
                format!("cannot match on values of type `{}`", self.type_name(ty)),
                span,
            ))
        }
    }

    /// Resolves and validates an item's declared type and records a
    /// placeholder value. The initializer is checked and evaluated later, in
    /// dependency order, by [`Checker::evaluate_item`]; the placeholder is
    /// never observed because evaluation only reads already-evaluated
    /// dependencies.
    fn declare_item(&mut self, item: &Item) -> Result<(), Diagnostic> {
        self.current_module = item.module.clone();
        let ty = self.resolve_type(&item.ty)?;
        if matches!(ty, Ty::Unit | Ty::Never) || ty.is_borrow() {
            return Err(Diagnostic::new(
                format!(
                    "items must have a value type (`bool`, `str`, an integer, struct, enum, or array), found `{}`",
                    self.type_name(ty)
                ),
                item.ty.span,
            ));
        }
        self.items.insert(
            qualified_name(&item.module, &item.name),
            ItemInfo {
                kind: item.kind,
                ty,
                value: ConstValue::Int(0),
            },
        );
        Ok(())
    }

    /// Checks an item's initializer and computes its constant value. Every
    /// item type is already declared and all of this item's dependencies have
    /// been evaluated.
    fn evaluate_item(&mut self, item: &mut Item) -> Result<(), Diagnostic> {
        self.current_module = item.module.clone();
        let key = qualified_name(&item.module, &item.name);
        let ty = self.items[&key].ty;
        self.check_expr(&mut item.init, Some(ty))?;
        let value = const_eval::evaluate(
            &item.init,
            &const_eval::ConstContext {
                items: &self.items,
                types: &self.env,
            },
        )?;
        let value = match (ty, value) {
            (Ty::Int(int), ConstValue::Int(bits)) => ConstValue::Int(int.normalize(bits)),
            (_, value) => value,
        };
        self.items.insert(
            key,
            ItemInfo {
                kind: item.kind,
                ty,
                value,
            },
        );
        Ok(())
    }

    /// Orders items so every initializer's item references are evaluated
    /// first. Returns item indices into `items`.
    fn item_evaluation_order(&self, items: &[Item]) -> Result<Vec<usize>, Diagnostic> {
        let mut index_of = BTreeMap::new();
        for (index, item) in items.iter().enumerate() {
            index_of.insert(qualified_name(&item.module, &item.name), index);
        }
        let mut dependencies = Vec::with_capacity(items.len());
        for item in items {
            let mut deps = Vec::new();
            collect_item_dependencies(&item.init, &item.module, &self.env.names, &mut deps);
            dependencies.push(deps);
        }
        let mut state = alloc::vec![0u8; items.len()];
        let mut order = Vec::with_capacity(items.len());
        for index in 0..items.len() {
            visit_item(
                index,
                items,
                &dependencies,
                &index_of,
                &mut state,
                &mut order,
            )?;
        }
        Ok(order)
    }

    fn check_function(&mut self, function: &mut FnDef) -> Result<(), Diagnostic> {
        self.current_module = function.module.clone();
        let signature = self.signatures[&qualified_name(&function.module, &function.name)].clone();
        self.current_ret = signature.ret;
        self.env.current_lifetimes = signature.lifetimes.clone();
        self.loop_stack.clear();
        self.scopes.clear();
        self.loans.clear();
        self.last_uses.clear();
        self.moved_places.clear();
        self.place_depth = 0;
        self.assign_target_depth = 0;
        self.stmt_seq = 0;
        let mut seq = 0;
        scan_block_uses(&function.body, &mut seq, &mut self.last_uses);
        self.push_scope();
        for (param, ty) in function.params.iter().zip(&signature.params) {
            let id = self.next_var_id;
            self.next_var_id += 1;
            if self.scopes[0]
                .insert(
                    param.name.clone(),
                    Var {
                        ty: *ty,
                        mutable: false,
                        id,
                    },
                )
                .is_some()
            {
                return Err(Diagnostic::new(
                    format!("parameter `{}` is declared more than once", param.name),
                    param.name_span,
                ));
            }
        }
        let flow = self.check_block(&mut function.body)?;
        self.pop_scope();
        self.env.current_lifetimes.clear();
        match (signature.ret, flow) {
            (Ty::Never, Flow::FallsThrough) => Err(Diagnostic::new(
                format!(
                    "function `{}` returns `!` but may finish normally",
                    function.name
                ),
                function.body.span,
            )),
            (ret, Flow::FallsThrough) if ret != Ty::Unit => Err(Diagnostic::new(
                format!(
                    "function `{}` may finish without returning a value",
                    function.name
                ),
                function.body.span,
            )),
            _ => Ok(()),
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(BTreeMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
        self.loans.retain(|loan| loan.depth <= self.scopes.len());
    }

    fn lookup_local(&self, name: &str) -> Option<Var> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).copied())
    }

    /// Resolves an already-checked variable name to its borrow-checking
    /// root: a local binding id or a canonical item name. Returns `None` for
    /// names that do not resolve to a place root (functions, enum variants).
    fn loan_root_for_name(&self, name: &str) -> Option<LoanRoot> {
        if let Some(var) = self.lookup_local(name) {
            return Some(LoanRoot::Local(var.id));
        }
        if self.items.contains_key(name) {
            return Some(LoanRoot::Item(String::from(name)));
        }
        None
    }

    /// Finds the root place of a place expression (`x`, `x.f`, `x[i]`,
    /// `*p`), used to attach borrow loans. Returns the root and the root
    /// variable's name for diagnostics, or `None` for non-place expressions
    /// (temporaries, calls, literals).
    fn place_root(&self, expr: &Expr) -> Option<(LoanRoot, String)> {
        match &expr.kind {
            ExprKind::Var(name) => self
                .loan_root_for_name(name)
                .map(|root| (root, name.clone())),
            ExprKind::Field { base, .. } | ExprKind::Index { base, .. } => self.place_root(base),
            ExprKind::Deref { expr: inner } => self.place_root(inner),
            _ => None,
        }
    }

    /// Rejects uses of the place rooted at `name` while live loans forbid
    /// them: any live loan rejects writes; a mutable loan also rejects
    /// reads. Shared loans allow reads, matching Rust's borrow rules.
    fn check_borrow_use(
        &self,
        root: &LoanRoot,
        name: &str,
        write: bool,
        span: Span,
    ) -> Result<(), Diagnostic> {
        if write {
            if self.loans.iter().any(|loan| loan.root == *root) {
                return Err(Diagnostic::new(
                    format!("cannot assign to `{name}` because it is borrowed"),
                    span,
                ));
            }
        } else if self
            .loans
            .iter()
            .any(|loan| loan.root == *root && loan.mutable)
        {
            return Err(Diagnostic::new(
                format!("cannot use `{name}` because it is mutably borrowed"),
                span,
            ));
        }
        Ok(())
    }

    /// Rejects creating a new loan on `name`'s root when live loans conflict:
    /// a mutable borrow conflicts with any existing loan; a shared borrow
    /// conflicts with an existing mutable loan.
    fn check_borrow_create(
        &self,
        root: &LoanRoot,
        name: &str,
        mutable: bool,
        span: Span,
    ) -> Result<(), Diagnostic> {
        for loan in &self.loans {
            if loan.root != *root {
                continue;
            }
            if mutable {
                return Err(Diagnostic::new(
                    format!("cannot borrow `{name}` as mutable because it is also borrowed"),
                    span,
                ));
            }
            if loan.mutable {
                return Err(Diagnostic::new(
                    format!(
                        "cannot borrow `{name}` as immutable because it is also borrowed as mutable"
                    ),
                    span,
                ));
            }
        }
        Ok(())
    }

    /// Records a new borrow loan. Loans start as statement-region temporaries;
    /// when a `let` initializer or assignment value produces a borrow-typed
    /// result, surviving loans from that expression are promoted to
    /// scope-region loans held by the binding (see `promote_loans`).
    fn record_loan(&mut self, root: LoanRoot, mutable: bool) {
        self.loans.push(Loan {
            root,
            mutable,
            region: LoanRegion::Statement,
            depth: self.scopes.len(),
            holder: None,
            seq: self.stmt_seq,
        });
    }

    /// Promotes statement-region loans created while checking an expression
    /// whose result is borrow-typed: the borrow may be stored in a binding or
    /// assignment target, so the loans must live until that holder's last use
    /// (or `depth` for assignment targets outside the current scope).
    /// `loans_start` is the loan count captured before the expression was
    /// checked; surviving loans before that index belong to enclosing
    /// statements and are untouched.
    fn promote_loans(&mut self, loans_start: usize, depth: usize) {
        for loan in &mut self.loans[loans_start..] {
            if loan.region == LoanRegion::Statement {
                loan.region = LoanRegion::Scope;
                loan.depth = depth;
            }
        }
    }

    /// Whether values of `ty` may contain borrows — `ty` itself is a
    /// reference/slice/trait object, or an aggregate (struct, enum, or array)
    /// whose fields or elements may. Drives loan promotion for `let` and
    /// assignments so borrows stored inside aggregates keep their pointees
    /// borrowed for as long as the aggregate value is live.
    fn ty_may_contain_borrow(&self, ty: Ty) -> bool {
        self.ty_may_contain_borrow_at(ty, 0)
    }

    fn ty_may_contain_borrow_at(&self, ty: Ty, depth: u32) -> bool {
        if depth > 8 {
            return false;
        }
        match ty {
            Ty::Ref { .. } | Ty::Slice { .. } | Ty::Dyn { .. } => true,
            Ty::Struct { index, .. } => self
                .env
                .struct_layout(index)
                .fields
                .iter()
                .any(|field| self.ty_may_contain_borrow_at(field.ty, depth + 1)),
            Ty::Enum { index, .. } => self.env.enum_layout(index).variants.iter().any(|variant| {
                variant
                    .fields
                    .iter()
                    .any(|field| self.ty_may_contain_borrow_at(*field, depth + 1))
            }),
            Ty::Array { element, .. } => {
                self.ty_may_contain_borrow_at(self.env.type_table[element as usize], depth + 1)
            }
            _ => false,
        }
    }

    /// The [`PlaceKey`] for a place expression rooted at a local binding,
    /// or `None` for non-place expressions and item-rooted places (statics
    /// are addressable forever and are never moved). Field accesses record
    /// the reference dereferences the checker performs implicitly so `r.f`
    /// and `(*r).f` produce the same key.
    fn expr_place_key(&self, expr: &Expr) -> Option<PlaceKey> {
        match &expr.kind {
            ExprKind::Var(name) => {
                let var = self.lookup_local(name)?;
                Some(PlaceKey {
                    id: var.id,
                    name: name.clone(),
                    steps: Vec::new(),
                })
            }
            ExprKind::Field { base, field, .. } => {
                let mut key = self.expr_place_key(base)?;
                let mut base_ty = base.ty;
                while let Ty::Ref { inner, .. } = base_ty {
                    key.steps.push(PlaceStep::Deref);
                    base_ty = self.env.type_table[inner as usize];
                }
                key.steps.push(PlaceStep::Field(field.clone()));
                Some(key)
            }
            ExprKind::Index { base, .. } => {
                let mut key = self.expr_place_key(base)?;
                key.steps.push(PlaceStep::Index);
                Some(key)
            }
            ExprKind::Deref { expr: inner } => {
                let mut key = self.expr_place_key(inner)?;
                key.steps.push(PlaceStep::Deref);
                Some(key)
            }
            _ => None,
        }
    }

    /// Whether `ty` is non-`Copy`: a top-level mutable borrow, or an
    /// aggregate containing one (struct fields, enum payloads, array
    /// elements). Aggregates of shared borrows and scalars stay `Copy`.
    fn ty_is_noncopy(&self, ty: Ty) -> bool {
        is_noncopy_ty(ty) || self.ty_contains_mut_borrow(ty, 0)
    }

    fn ty_contains_mut_borrow(&self, ty: Ty, depth: u32) -> bool {
        if depth > 8 {
            return false;
        }
        match ty {
            Ty::Ref { mutable: true, .. }
            | Ty::Slice { mutable: true, .. }
            | Ty::Dyn { mutable: true, .. } => true,
            Ty::Struct { index, .. } => self
                .env
                .struct_layout(index)
                .fields
                .iter()
                .any(|field| self.ty_contains_mut_borrow(field.ty, depth + 1)),
            Ty::Enum { index, .. } => self.env.enum_layout(index).variants.iter().any(|variant| {
                variant
                    .fields
                    .iter()
                    .any(|field| self.ty_contains_mut_borrow(*field, depth + 1))
            }),
            Ty::Array { element, .. } => {
                self.ty_contains_mut_borrow(self.env.type_table[element as usize], depth + 1)
            }
            _ => false,
        }
    }

    /// Reports a read of a place whose non-`Copy` value was already moved:
    /// the read conflicts when it is the moved place, contains it, or lies
    /// inside it.
    fn check_place_moved(&self, key: &PlaceKey, span: Span) -> Result<(), Diagnostic> {
        if self
            .moved_places
            .iter()
            .any(|moved| place_keys_conflict(moved, key))
        {
            return Err(Diagnostic::new(
                format!("use of moved value `{}`", place_key_display(key)),
                span,
            ));
        }
        Ok(())
    }

    /// Reports a place-context use (navigation or borrow) of a moved place:
    /// conflicts only when the use lies inside the moved place, so sibling
    /// projections through a shared ancestor remain allowed.
    fn check_place_used(&self, key: &PlaceKey, span: Span) -> Result<(), Diagnostic> {
        if self
            .moved_places
            .iter()
            .any(|moved| place_key_within(moved, key))
        {
            return Err(Diagnostic::new(
                format!("use of moved value `{}`", place_key_display(key)),
                span,
            ));
        }
        Ok(())
    }

    /// Clears moved marks for `target` and everything inside it: assigning
    /// to a place reinitializes it (and any moved sub-place), matching
    /// Rust's reinitialization rules for `let mut` bindings.
    fn clear_moved_place(&mut self, target: &Expr) {
        let Some(key) = self.expr_place_key(target) else {
            return;
        };
        self.moved_places
            .retain(|moved| !(moved.id == key.id && moved.steps.starts_with(&key.steps)));
    }

    /// Transfers loans held by bindings that were moved while checking the
    /// current initializer/assigned value to `new_holder`. When a mutable
    /// reference moves into an aggregate or another binding, the pointee
    /// must stay borrowed under the destination's lifetime, not the moved
    /// binding's last use.
    fn reholder_moved_loans(
        &mut self,
        moved_before: &BTreeSet<PlaceKey>,
        new_holder: Option<&str>,
    ) {
        let moved: Vec<String> = self
            .moved_places
            .iter()
            .filter(|key| !moved_before.contains(*key))
            .map(|key| key.name.clone())
            .collect();
        if moved.is_empty() {
            return;
        }
        for loan in &mut self.loans {
            if loan.region == LoanRegion::Scope
                && loan
                    .holder
                    .as_deref()
                    .is_some_and(|holder| moved.iter().any(|name| name == holder))
            {
                loan.holder = new_holder.map(String::from);
            }
        }
    }

    /// Checks an expression that forms (part of) a place — a dereference
    /// operand, field/index base, reference operand, or `.len()` receiver.
    /// Reading a mutable reference binding in place context borrows or
    /// reborrows it rather than moving it, so the read is exempt from move
    /// tracking while still reporting already-moved bindings.
    fn check_place_expr(&mut self, expr: &mut Expr) -> Result<Ty, Diagnostic> {
        self.place_depth += 1;
        let result = self.check_expr(expr, None);
        self.place_depth -= 1;
        let ty = result?;
        // Navigating through or borrowing a moved mutable-reference place is
        // a use of the moved value. Aggregate-typed places are skipped here:
        // their borrow fields are tracked individually in value position.
        if self.assign_target_depth == 0
            && is_noncopy_ty(ty)
            && let Some(key) = self.expr_place_key(expr)
        {
            self.check_place_used(&key, expr.span)?;
        }
        Ok(ty)
    }

    /// Checks a call argument against its parameter type. A place expression
    /// of mutable-reference type passed to a mutable-reference parameter is
    /// implicitly reborrowed (`f(r)` behaves as `f(&mut *r)`): the binding is
    /// not moved, and the reborrow conflicts with other live borrows of the
    /// same place for the duration of the call. Non-place arguments and
    /// shared-reference parameters keep ordinary move/copy semantics.
    /// `expected` is passed to [`Checker::check_expr`] unchanged; callers
    /// erase named parameter regions before calling when the callee binds
    /// them per call.
    fn check_call_argument(
        &mut self,
        argument: &mut Expr,
        expected: Option<Ty>,
        reborrow_mut: bool,
        span: Span,
    ) -> Result<Ty, Diagnostic> {
        let reborrow = reborrow_mut && expr_is_place(argument);
        let argument_ty = if reborrow {
            self.place_depth += 1;
            let result = self.check_expr(argument, expected);
            self.place_depth -= 1;
            let ty = result?;
            // Reborrowing a moved place is a use of the moved value.
            if is_noncopy_ty(ty)
                && let Some(key) = self.expr_place_key(argument)
            {
                self.check_place_used(&key, argument.span)?;
            }
            ty
        } else {
            self.check_expr(argument, expected)?
        };
        if reborrow && let Some((root, name)) = self.place_root(argument) {
            self.check_borrow_create(&root, &name, true, span)?;
            self.record_loan(root, true);
        }
        Ok(argument_ty)
    }

    /// The lifetime region a `&expr`/`&mut expr` borrow of `expr`'s place
    /// receives: `Local` for locals, `Static` for items, the pointee's region
    /// when the place is reached through a reference (`&self.field`, `&*p`),
    /// and `Temp` for temporaries.
    fn borrow_region(&self, expr: &Expr) -> Region {
        match &expr.kind {
            ExprKind::Var(name) => {
                if self.lookup_local(name).is_some() {
                    Region::Local
                } else {
                    Region::Static
                }
            }
            ExprKind::Field { base, .. } | ExprKind::Index { base, .. } => {
                // `base.field`/`base[i]` reaches through `base`'s reference
                // when `base` itself is a borrow (`self.field` with
                // `self: &'a S`, `slice[i]`).
                if let Some(region) = top_region(base.ty)
                    && !matches!(region, Region::Infer)
                {
                    return region;
                }
                self.borrow_region(base)
            }
            ExprKind::Deref { expr: base } => top_region(base.ty).unwrap_or(Region::Temp),
            _ => Region::Temp,
        }
    }

    /// Whether a value of region `actual` may be used where region `expected`
    /// is required. `Infer` is compatible with everything (it adopts the
    /// other side). In shared (covariant) positions a region outliving the
    /// expected one coerces: `'static` outlives all, and named signature
    /// regions outlive `Local`/`Temp` borrows — the same `Temp < Local <
    /// Named < 'static` order [`Checker::meet_regions`] uses. Mutable
    /// positions are invariant: regions must be equal.
    fn region_compatible(&self, actual: Region, expected: Region, mutable: bool) -> bool {
        match (actual, expected) {
            (Region::Infer, _) | (_, Region::Infer) => true,
            (actual, expected) if actual == expected => true,
            _ if !mutable => region_rank(actual) > region_rank(expected),
            _ => false,
        }
    }

    /// Computes the meet (shorter) of two regions for repeated bindings of
    /// one lifetime parameter: the parameter region must not outlive any
    /// argument, so `Temp < Local < Named(_) < Static`. Two different named
    /// regions have no expressible meet and are incompatible; `Infer`
    /// adopts the other side.
    fn meet_regions(&self, a: Region, b: Region, span: Span) -> Result<Region, Diagnostic> {
        use Region::*;
        Ok(match (a, b) {
            (Infer, other) | (other, Infer) => other,
            (x, y) if x == y => x,
            (Named(_), Named(_)) => {
                return Err(Diagnostic::new(
                    "arguments have incompatible regions for the same lifetime parameter",
                    span,
                ));
            }
            (Static, other) | (other, Static) => other,
            (Named(_), Local | Temp) | (Local | Temp, Named(_)) => {
                if matches!(a, Local | Temp) {
                    a
                } else {
                    b
                }
            }
            (Local, Temp) | (Temp, Local) => Temp,
            _ => a,
        })
    }

    /// Whether `ty` contains a [`Region::Named`] region in a position
    /// `erase_top_region` cannot reach: inside an aggregate's region or type
    /// arguments, or nested inside another type. Call arguments with such a
    /// parameter type are checked without an expected type and verified
    /// after region binding instead.
    fn ty_has_nested_named_region(&self, ty: Ty) -> bool {
        fn go(env: &TypeEnv, ty: Ty, depth: usize) -> bool {
            if depth >= 8 {
                return false;
            }
            match ty {
                Ty::Ref { inner, .. } | Ty::Slice { element: inner, .. } => {
                    go(env, env.type_table[inner as usize], depth + 1)
                }
                Ty::Array { element, .. } => go(env, env.type_table[element as usize], depth + 1),
                Ty::Struct { index, .. } => {
                    let entry = &env.structs[index as usize];
                    entry
                        .region_arguments
                        .iter()
                        .any(|region| matches!(region, Region::Named(_)))
                        || entry
                            .type_arguments
                            .iter()
                            .any(|argument| go(env, *argument, depth + 1))
                }
                Ty::Enum { index, .. } => {
                    let entry = &env.enums[index as usize];
                    entry
                        .region_arguments
                        .iter()
                        .any(|region| matches!(region, Region::Named(_)))
                        || entry
                            .type_arguments
                            .iter()
                            .any(|argument| go(env, *argument, depth + 1))
                }
                _ => false,
            }
        }
        go(&self.env, ty, 0)
    }

    /// Binds a call's lifetime regions structurally: the parameter type's
    /// named regions — at the top level of a borrow and inside aggregate
    /// region/type arguments — take the meet of the corresponding argument
    /// regions.
    fn bind_regions_deep(
        &self,
        param_ty: Ty,
        arg_ty: Ty,
        bindings: &mut BTreeMap<u32, Region>,
        span: Span,
    ) -> Result<(), Diagnostic> {
        if let (Some(param_region), Some(arg_region)) = (top_region(param_ty), top_region(arg_ty)) {
            if let Region::Named(id) = param_region {
                match bindings.get(&id) {
                    Some(&bound) => {
                        let merged = self.meet_regions(arg_region, bound, span)?;
                        bindings.insert(id, merged);
                    }
                    None => {
                        bindings.insert(id, arg_region);
                    }
                }
            }
        }
        match (param_ty, arg_ty) {
            (
                Ty::Ref { inner, .. } | Ty::Slice { element: inner, .. },
                Ty::Ref {
                    inner: arg_inner, ..
                }
                | Ty::Slice {
                    element: arg_inner, ..
                },
            ) => {
                let param_inner = self.env.type_table[inner as usize];
                let arg_inner = self.env.type_table[arg_inner as usize];
                self.bind_regions_deep(param_inner, arg_inner, bindings, span)?;
            }
            (
                Ty::Array { element, .. },
                Ty::Array {
                    element: arg_element,
                    ..
                },
            ) => {
                let param_inner = self.env.type_table[element as usize];
                let arg_inner = self.env.type_table[arg_element as usize];
                self.bind_regions_deep(param_inner, arg_inner, bindings, span)?;
            }
            (
                Ty::Struct { index, .. },
                Ty::Struct {
                    index: arg_index, ..
                },
            ) => {
                let (param_entry, arg_entry) = (
                    &self.env.structs[index as usize],
                    &self.env.structs[arg_index as usize],
                );
                if param_entry.template == arg_entry.template && param_entry.template.is_some() {
                    for (param_region, arg_region) in param_entry
                        .region_arguments
                        .iter()
                        .zip(&arg_entry.region_arguments)
                    {
                        if let Region::Named(id) = param_region {
                            match bindings.get(id) {
                                Some(&bound) => {
                                    let merged = self.meet_regions(*arg_region, bound, span)?;
                                    bindings.insert(*id, merged);
                                }
                                None => {
                                    bindings.insert(*id, *arg_region);
                                }
                            }
                        }
                    }
                    for (param_arg, arg_arg) in param_entry
                        .type_arguments
                        .iter()
                        .zip(&arg_entry.type_arguments)
                    {
                        self.bind_regions_deep(*param_arg, *arg_arg, bindings, span)?;
                    }
                }
            }
            (
                Ty::Enum { index, .. },
                Ty::Enum {
                    index: arg_index, ..
                },
            ) => {
                let (param_entry, arg_entry) = (
                    &self.env.enums[index as usize],
                    &self.env.enums[arg_index as usize],
                );
                if param_entry.template == arg_entry.template && param_entry.template.is_some() {
                    for (param_region, arg_region) in param_entry
                        .region_arguments
                        .iter()
                        .zip(&arg_entry.region_arguments)
                    {
                        if let Region::Named(id) = param_region {
                            match bindings.get(id) {
                                Some(&bound) => {
                                    let merged = self.meet_regions(*arg_region, bound, span)?;
                                    bindings.insert(*id, merged);
                                }
                                None => {
                                    bindings.insert(*id, *arg_region);
                                }
                            }
                        }
                    }
                    for (param_arg, arg_arg) in param_entry
                        .type_arguments
                        .iter()
                        .zip(&arg_entry.type_arguments)
                    {
                        self.bind_regions_deep(*param_arg, *arg_arg, bindings, span)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Rebuilds `ty` with every [`Region::Named`] replaced by its call-site
    /// binding (unbound regions become [`Region::Temp`]). Aggregate instances
    /// are re-instantiated with the substituted region and type arguments.
    fn substitute_regions_deep(
        &mut self,
        ty: Ty,
        bindings: &BTreeMap<u32, Region>,
        span: Span,
    ) -> Result<Ty, Diagnostic> {
        let subst_region = |region: Region| match region {
            Region::Named(id) => bindings.get(&id).copied().unwrap_or(Region::Temp),
            other => other,
        };
        match ty {
            Ty::Ref {
                inner,
                mutable,
                region,
                ..
            } => {
                let inner_ty = self.substitute_regions_deep(
                    self.env.type_table[inner as usize],
                    bindings,
                    span,
                )?;
                make_ref_type(
                    &mut self.env.type_table,
                    inner_ty,
                    mutable,
                    subst_region(region),
                    span,
                )
            }
            Ty::Slice {
                element,
                mutable,
                region,
                ..
            } => {
                let element_ty = self.substitute_regions_deep(
                    self.env.type_table[element as usize],
                    bindings,
                    span,
                )?;
                make_slice_type(
                    &mut self.env.type_table,
                    element_ty,
                    mutable,
                    subst_region(region),
                    span,
                )
            }
            Ty::Array {
                element, length, ..
            } => {
                let element_ty = self.substitute_regions_deep(
                    self.env.type_table[element as usize],
                    bindings,
                    span,
                )?;
                if element_ty == self.env.type_table[element as usize] {
                    return Ok(ty);
                }
                make_array_type(
                    &mut self.env.type_table,
                    element_ty,
                    u64::from(length),
                    span,
                )
            }
            Ty::Struct { index, .. } => {
                let entry = &self.env.structs[index as usize];
                let Some(template) = entry.template.clone() else {
                    return Ok(ty);
                };
                let old_type_arguments = entry.type_arguments.clone();
                let old_region_arguments = entry.region_arguments.clone();
                let mut type_arguments = Vec::with_capacity(old_type_arguments.len());
                let mut changed = false;
                for argument in &old_type_arguments {
                    let substituted = self.substitute_regions_deep(*argument, bindings, span)?;
                    changed |= substituted != *argument;
                    type_arguments.push(substituted);
                }
                let region_arguments: Vec<Region> = old_region_arguments
                    .iter()
                    .map(|region| subst_region(*region))
                    .collect();
                if !changed && region_arguments == old_region_arguments {
                    return Ok(ty);
                }
                self.env
                    .instantiate_type(&template, &type_arguments, &region_arguments, span)
            }
            Ty::Enum { index, .. } => {
                let entry = &self.env.enums[index as usize];
                let Some(template) = entry.template.clone() else {
                    return Ok(ty);
                };
                let old_type_arguments = entry.type_arguments.clone();
                let old_region_arguments = entry.region_arguments.clone();
                let mut type_arguments = Vec::with_capacity(old_type_arguments.len());
                let mut changed = false;
                for argument in &old_type_arguments {
                    let substituted = self.substitute_regions_deep(*argument, bindings, span)?;
                    changed |= substituted != *argument;
                    type_arguments.push(substituted);
                }
                let region_arguments: Vec<Region> = old_region_arguments
                    .iter()
                    .map(|region| subst_region(*region))
                    .collect();
                if !changed && region_arguments == old_region_arguments {
                    return Ok(ty);
                }
                self.env
                    .instantiate_type(&template, &type_arguments, &region_arguments, span)
            }
            _ => Ok(ty),
        }
    }

    /// Whether two aggregate instances of the same template are compatible
    /// modulo lifetime regions: type arguments compare recursively and
    /// region arguments compare covariantly (rustz aggregates are plain
    /// data — covariant in every parameter — except under a `&mut`
    /// borrow, where `covariant` is already false and regions must match).
    fn aggregate_instances_compatible(
        &self,
        is_struct: bool,
        actual_index: u32,
        expected_index: u32,
        covariant: bool,
    ) -> bool {
        let (
            actual_template,
            expected_template,
            actual_type_args,
            expected_type_args,
            actual_regions,
            expected_regions,
        ) = if is_struct {
            let actual = &self.env.structs[actual_index as usize];
            let expected = &self.env.structs[expected_index as usize];
            (
                &actual.template,
                &expected.template,
                &actual.type_arguments,
                &expected.type_arguments,
                &actual.region_arguments,
                &expected.region_arguments,
            )
        } else {
            let actual = &self.env.enums[actual_index as usize];
            let expected = &self.env.enums[expected_index as usize];
            (
                &actual.template,
                &expected.template,
                &actual.type_arguments,
                &expected.type_arguments,
                &actual.region_arguments,
                &expected.region_arguments,
            )
        };
        if actual_template.is_none() || actual_template != expected_template {
            return false;
        }
        if actual_type_args.len() != expected_type_args.len()
            || actual_regions.len() != expected_regions.len()
        {
            return false;
        }
        for (actual_arg, expected_arg) in actual_type_args.iter().zip(expected_type_args) {
            if !self.tys_compatible_modulo_regions(*actual_arg, *expected_arg, covariant) {
                return false;
            }
        }
        for (actual_region, expected_region) in actual_regions.iter().zip(expected_regions) {
            if !self.region_compatible(*actual_region, *expected_region, !covariant) {
                return false;
            }
        }
        true
    }

    /// Whether `actual` and `expected` are the same type modulo lifetime
    /// regions: identical structure and type arguments, with regions
    /// compared by [`Checker::region_compatible`]. `covariant` is false
    /// inside mutable borrows, where nested regions must match exactly.
    fn tys_compatible_modulo_regions(&self, actual: Ty, expected: Ty, covariant: bool) -> bool {
        if actual == expected {
            return true;
        }
        match (actual, expected) {
            (
                Ty::Ref {
                    inner: actual_inner,
                    mutable: actual_mutable,
                    region: actual_region,
                    ..
                },
                Ty::Ref {
                    inner: expected_inner,
                    mutable: expected_mutable,
                    region: expected_region,
                    ..
                },
            ) => {
                actual_mutable == expected_mutable
                    && self.region_compatible(
                        actual_region,
                        expected_region,
                        actual_mutable || !covariant,
                    )
                    && self.tys_compatible_modulo_regions(
                        self.env.type_table[actual_inner as usize],
                        self.env.type_table[expected_inner as usize],
                        covariant && !actual_mutable,
                    )
            }
            (
                Ty::Slice {
                    element: actual_element,
                    mutable: actual_mutable,
                    region: actual_region,
                    ..
                },
                Ty::Slice {
                    element: expected_element,
                    mutable: expected_mutable,
                    region: expected_region,
                    ..
                },
            ) => {
                actual_mutable == expected_mutable
                    && self.region_compatible(
                        actual_region,
                        expected_region,
                        actual_mutable || !covariant,
                    )
                    && self.tys_compatible_modulo_regions(
                        self.env.type_table[actual_element as usize],
                        self.env.type_table[expected_element as usize],
                        covariant && !actual_mutable,
                    )
            }
            (
                Ty::Dyn {
                    trait_index: actual_trait,
                    mutable: actual_mutable,
                    region: actual_region,
                },
                Ty::Dyn {
                    trait_index: expected_trait,
                    mutable: expected_mutable,
                    region: expected_region,
                },
            ) => {
                actual_trait == expected_trait
                    && actual_mutable == expected_mutable
                    && self.region_compatible(
                        actual_region,
                        expected_region,
                        actual_mutable || !covariant,
                    )
            }
            (
                Ty::Array {
                    element: actual_element,
                    length: actual_length,
                    ..
                },
                Ty::Array {
                    element: expected_element,
                    length: expected_length,
                    ..
                },
            ) => {
                actual_length == expected_length
                    && self.tys_compatible_modulo_regions(
                        self.env.type_table[actual_element as usize],
                        self.env.type_table[expected_element as usize],
                        covariant,
                    )
            }
            (
                Ty::Struct { index: actual, .. },
                Ty::Struct {
                    index: expected, ..
                },
            ) => self.aggregate_instances_compatible(true, actual, expected, covariant),
            (
                Ty::Enum { index: actual, .. },
                Ty::Enum {
                    index: expected, ..
                },
            ) => self.aggregate_instances_compatible(false, actual, expected, covariant),
            _ => false,
        }
    }

    /// Binds the template lifetime parameter `name` to `region`, taking the
    /// meet when the same parameter is inferred from several fields.
    fn bind_inferred_region(
        &self,
        bindings: &mut BTreeMap<String, Region>,
        name: &str,
        region: Region,
        span: Span,
    ) -> Result<(), Diagnostic> {
        if name == "static" || name == "_" {
            return Ok(());
        }
        match bindings.get(name) {
            Some(&bound) => {
                let merged = self.meet_regions(region, bound, span)?;
                bindings.insert(String::from(name), merged);
            }
            None => {
                bindings.insert(String::from(name), region);
            }
        }
        Ok(())
    }

    /// Infers template lifetime bindings for an aggregate literal by walking
    /// a field or payload `TypeExpr` against the checked argument's type:
    /// `&'a T` binds `'a` to the reference's region, `Inner<'a>` binds `'a`
    /// to the instance's corresponding region argument, and the walk
    /// recurses through arrays, references, and generic type arguments.
    fn infer_regions_from_type_expr(
        &mut self,
        type_expr: &TypeExpr,
        actual: Ty,
        bindings: &mut BTreeMap<String, Region>,
        span: Span,
    ) -> Result<(), Diagnostic> {
        match &type_expr.kind {
            TypeExprKind::Ref {
                lifetime, inner, ..
            } => {
                let Ty::Ref {
                    inner: actual_inner,
                    region,
                    ..
                } = actual
                else {
                    return Ok(());
                };
                if let Some(name) = lifetime.as_deref() {
                    self.bind_inferred_region(bindings, name, region, span)?;
                }
                self.infer_regions_from_type_expr(
                    inner,
                    self.env.type_table[actual_inner as usize],
                    bindings,
                    span,
                )
            }
            TypeExprKind::Slice {
                lifetime, element, ..
            } => {
                // The initializer may still be `&array` (the slice coercion
                // runs later), so accept a reference to an array too.
                let (actual_element, region) = match actual {
                    Ty::Slice {
                        element: actual_element,
                        region,
                        ..
                    } => (self.env.type_table[actual_element as usize], region),
                    Ty::Ref { inner, region, .. } => {
                        let Ty::Array {
                            element: actual_element,
                            ..
                        } = self.env.type_table[inner as usize]
                        else {
                            return Ok(());
                        };
                        (self.env.type_table[actual_element as usize], region)
                    }
                    _ => return Ok(()),
                };
                if let Some(name) = lifetime.as_deref() {
                    self.bind_inferred_region(bindings, name, region, span)?;
                }
                self.infer_regions_from_type_expr(element, actual_element, bindings, span)
            }
            TypeExprKind::DynRef { lifetime, .. } => {
                // `&T` initializers coerce to `&dyn Trait` after inference.
                let region = match actual {
                    Ty::Dyn { region, .. } | Ty::Ref { region, .. } => region,
                    _ => return Ok(()),
                };
                if let Some(name) = lifetime.as_deref() {
                    self.bind_inferred_region(bindings, name, region, span)?;
                }
                Ok(())
            }
            TypeExprKind::Array { element, .. } => {
                let Ty::Array {
                    element: actual_element,
                    ..
                } = actual
                else {
                    return Ok(());
                };
                self.infer_regions_from_type_expr(
                    element,
                    self.env.type_table[actual_element as usize],
                    bindings,
                    span,
                )
            }
            TypeExprKind::Generic {
                path,
                lifetimes,
                arguments,
            } => {
                let Some(TypeName::Generic(_)) =
                    self.env
                        .names
                        .resolve_type_path(&self.current_module, path, type_expr.span)?
                else {
                    return Ok(());
                };
                let (actual_type_arguments, actual_region_arguments) = match actual {
                    Ty::Struct { index, .. } => {
                        self.env.ensure_struct(index as usize, type_expr.span)?;
                        let entry = &self.env.structs[index as usize];
                        (entry.type_arguments.clone(), entry.region_arguments.clone())
                    }
                    Ty::Enum { index, .. } => {
                        self.env.ensure_enum(index as usize, type_expr.span)?;
                        let entry = &self.env.enums[index as usize];
                        (entry.type_arguments.clone(), entry.region_arguments.clone())
                    }
                    _ => return Ok(()),
                };
                for (name, region) in lifetimes.iter().zip(&actual_region_arguments) {
                    self.bind_inferred_region(bindings, name, *region, span)?;
                }
                for (argument, concrete) in arguments.iter().zip(&actual_type_arguments) {
                    self.infer_regions_from_type_expr(argument, *concrete, bindings, span)?;
                }
                Ok(())
            }
            TypeExprKind::Named(_) => Ok(()),
        }
    }

    /// Collects the template's lifetime bindings for an aggregate literal:
    /// seeded from `expected`'s region arguments when it instantiates the
    /// same template, then refined from each field or payload initializer.
    /// Every declared lifetime parameter must end up bound.
    fn infer_aggregate_regions(
        &mut self,
        is_struct: bool,
        template: &str,
        lifetime_params: &[String],
        field_exprs: &[(&TypeExpr, Ty, Span)],
        expected: Option<Ty>,
        span: Span,
    ) -> Result<Vec<Region>, Diagnostic> {
        if lifetime_params.is_empty() {
            return Ok(Vec::new());
        }
        let mut bindings: BTreeMap<String, Region> = BTreeMap::new();
        if let Some(expected_ty) = expected {
            let index = match expected_ty {
                Ty::Struct { index, .. } if is_struct => Some(index),
                Ty::Enum { index, .. } if !is_struct => Some(index),
                _ => None,
            };
            if let Some(index) = index {
                if is_struct {
                    self.env.ensure_struct(index as usize, span)?;
                } else {
                    self.env.ensure_enum(index as usize, span)?;
                }
                let entry_template = if is_struct {
                    self.env.structs[index as usize].template.clone()
                } else {
                    self.env.enums[index as usize].template.clone()
                };
                if entry_template.as_deref() == Some(template) {
                    let region_arguments = if is_struct {
                        self.env.structs[index as usize].region_arguments.clone()
                    } else {
                        self.env.enums[index as usize].region_arguments.clone()
                    };
                    for (name, region) in lifetime_params.iter().zip(&region_arguments) {
                        self.bind_inferred_region(&mut bindings, name, *region, span)?;
                    }
                }
            }
        }
        for (type_expr, actual, expr_span) in field_exprs {
            self.infer_regions_from_type_expr(type_expr, *actual, &mut bindings, *expr_span)?;
        }
        // A lifetime parameter no initializer constrains (a unit variant's
        // unused region, for example) becomes `Infer`: the instance accepts
        // any region at use sites, like an elided `'_`.
        let mut regions = Vec::with_capacity(lifetime_params.len());
        for name in lifetime_params {
            regions.push(bindings.remove(name).unwrap_or(Region::Infer));
        }
        Ok(regions)
    }

    fn expect_type(&self, actual: Ty, expected: Ty, span: Span) -> Result<(), Diagnostic> {
        if actual == expected || actual == Ty::Never {
            return Ok(());
        }
        // References and slices differing only in lifetime region are
        // compatible when the regions are.
        if let Some((actual_region, expected_region, mutable)) = same_borrow_shape(actual, expected)
            && self.region_compatible(actual_region, expected_region, mutable)
        {
            return Ok(());
        }
        // Aggregate instances of the same template whose region arguments
        // differ only covariantly are compatible too.
        if self.tys_compatible_modulo_regions(actual, expected, true) {
            return Ok(());
        }
        Err(Diagnostic::new(
            format!(
                "expected `{}`, found `{}`",
                self.type_name(expected),
                self.type_name(actual)
            ),
            span,
        ))
    }

    fn check_block(&mut self, block: &mut Block) -> Result<Flow, Diagnostic> {
        self.push_scope();
        let mut flow = Flow::FallsThrough;
        for statement in &mut block.statements {
            self.stmt_seq += 1;
            let seq = self.stmt_seq;
            if self.check_statement(statement)? == Flow::Diverges {
                flow = Flow::Diverges;
            }
            // Statement-region loans model borrows consumed within one
            // statement; loans from enclosing statements sit at a shallower
            // depth and survive. Scope loans additionally expire after their
            // holder binding's last use (an NLL-style approximation keyed by
            // name), falling back to the creation statement when the holder
            // is never read.
            self.loans.retain(|loan| {
                if loan.region == LoanRegion::Statement {
                    return loan.depth < self.scopes.len();
                }
                if let Some(holder) = &loan.holder {
                    let last = self.last_uses.get(holder).copied().unwrap_or(loan.seq);
                    if last <= seq {
                        return false;
                    }
                }
                true
            });
        }
        self.pop_scope();
        Ok(flow)
    }

    /// True when `field` of `structure` is visible from the current module:
    /// public fields are visible everywhere, private fields only from the
    /// struct's declaring module and its descendants.
    fn field_is_visible(&self, structure: &StructLayout, field: &StructField) -> bool {
        field.public || module_is_accessible(&self.current_module, &structure.module)
    }

    /// Validates trait definitions: unique method names, parameter types, and
    /// return types.
    fn validate_traits(&mut self, traits: &[TraitDef]) -> Result<(), Diagnostic> {
        let empty: BTreeMap<String, Ty> = BTreeMap::new();
        for definition in traits {
            self.current_module = definition.module.clone();
            let mut seen: BTreeMap<String, ()> = BTreeMap::new();
            for method in &definition.methods {
                if seen.insert(method.name.clone(), ()).is_some() {
                    return Err(Diagnostic::new(
                        format!(
                            "method `{}` is defined more than once in trait `{}`",
                            method.name, definition.name
                        ),
                        method.name_span,
                    ));
                }
                // Resolve under the method's lifetime parameters so `'a`
                // annotations are in scope; also validates unused lifetimes.
                let lifetimes = self.env.begin_signature_lifetimes(&method.lifetime_params);
                for param in &method.params {
                    if param.ty.mentions_self() {
                        continue;
                    }
                    let ty = self.env.resolve(&definition.module, &param.ty, &empty)?;
                    if ty == Ty::Never {
                        return Err(Diagnostic::new(
                            "the never type `!` cannot be used as a parameter type",
                            param.ty.span,
                        ));
                    }
                }
                if let Some(ret) = &method.ret {
                    if !ret.mentions_self() {
                        self.env.resolve(&definition.module, ret, &empty)?;
                    }
                }
                self.env
                    .finish_signature_lifetimes(&lifetimes, method.name_span)?;
            }
        }
        Ok(())
    }

    /// Validates trait names in type-parameter bounds of generic functions
    /// before any instantiation occurs.
    fn validate_function_bounds(&mut self) -> Result<(), Diagnostic> {
        let templates: Vec<(String, Vec<TypeParam>)> = self
            .env
            .templates
            .functions
            .values()
            .map(|function| (function.module.clone(), function.type_params.clone()))
            .collect();
        for (module, type_params) in templates {
            for param in type_params {
                for bound in &param.bounds {
                    if self
                        .env
                        .names
                        .resolve_trait_path(&module, &bound.path, bound.span)?
                        .is_none()
                    {
                        return Err(Diagnostic::new(
                            format!("unknown trait `{}`", bound.path),
                            bound.span,
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn check_method_signature_matches(
        &mut self,
        impl_module: &str,
        method: &ImplMethod,
        trait_module: &str,
        trait_method: &TraitMethodSig,
        target_name: &str,
        trait_name: &str,
        parameters: &BTreeMap<String, Ty>,
    ) -> Result<(), Diagnostic> {
        if method.receiver != trait_method.receiver {
            return Err(Diagnostic::new(
                format!(
                    "method `{}` receiver does not match trait `{trait_name}` (expected {}, found {})",
                    method.name,
                    receiver_label(trait_method.receiver),
                    receiver_label(method.receiver)
                ),
                method.name_span,
            ));
        }
        if method.params.len() != trait_method.params.len() {
            return Err(Diagnostic::new(
                format!(
                    "method `{}` has {} parameter(s) in trait `{trait_name}` but {} were supplied in `impl {trait_name} for {target_name}`",
                    method.name,
                    trait_method.params.len(),
                    method.params.len()
                ),
                method.name_span,
            ));
        }
        // Resolve both signatures under their own lifetime parameters and
        // compare with regions normalized to first-appearance indices, so
        // alpha-equivalent lifetimes match but different region structure
        // (including `'static`) does not.
        let Some(&target) = parameters.get("Self") else {
            return Err(Diagnostic::new(
                "internal error: `Self` type parameter missing during impl check",
                method.name_span,
            ));
        };
        let (trait_params, trait_ret) = resolve_method_signature(
            &mut self.env,
            trait_module,
            &trait_method.lifetime_params,
            trait_method.receiver,
            target,
            &trait_method.params,
            &trait_method.ret,
            parameters,
            trait_method.name_span,
        )?;
        let (impl_params, impl_ret) = resolve_method_signature(
            &mut self.env,
            impl_module,
            &method.lifetime_params,
            method.receiver,
            target,
            &method.params,
            &method.ret,
            parameters,
            method.name_span,
        )?;
        let (trait_params, trait_ret) = normalize_signature_regions(&trait_params, trait_ret);
        let (impl_params, impl_ret) = normalize_signature_regions(&impl_params, impl_ret);
        if trait_params.len() != impl_params.len() {
            return Err(Diagnostic::new(
                format!(
                    "method `{}` parameter count does not match trait `{trait_name}`",
                    method.name
                ),
                method.name_span,
            ));
        }
        // `impl_params`/`trait_params` include a leading `self` type when the
        // method has a receiver; `method.params` does not.
        let self_offset = usize::from(method.receiver.is_some());
        for (position, (impl_ty, trait_ty)) in impl_params.iter().zip(&trait_params).enumerate() {
            if impl_ty != trait_ty {
                let param_index = position.saturating_sub(self_offset);
                return Err(Diagnostic::new(
                    format!(
                        "method `{}` parameter {} does not match trait `{trait_name}`: expected `{}`, found `{}`",
                        method.name,
                        param_index + 1,
                        self.env.type_name(*trait_ty),
                        self.env.type_name(*impl_ty)
                    ),
                    method
                        .params
                        .get(param_index)
                        .map_or(method.name_span, |param| param.ty.span),
                ));
            }
        }
        if impl_ret != trait_ret {
            return Err(Diagnostic::new(
                format!(
                    "method `{}` return type does not match trait `{trait_name}`: expected `{}`, found `{}`",
                    method.name,
                    self.env.type_name(trait_ret),
                    self.env.type_name(impl_ret)
                ),
                method
                    .ret
                    .as_ref()
                    .map_or(method.name_span, |ty| ty.span),
            ));
        }
        Ok(())
    }

    /// Resolves impl blocks, validates trait implementations, registers
    /// methods as synthetic concrete functions, and fills the method/trait
    /// tables used by method calls and generic bounds. Trait methods with
    /// default bodies are materialized for impls that omit them.
    fn register_impls(&mut self, impls: &[ImplBlock]) -> Result<(), Diagnostic> {
        let empty: BTreeMap<String, Ty> = BTreeMap::new();
        for block in impls {
            self.current_module = block.module.clone();
            let trait_info: Option<(String, TraitDef)> = match &block.trait_name {
                Some(trait_name) => {
                    let resolved = self.env.names.resolve_trait_path(
                        &block.module,
                        trait_name,
                        block.trait_span,
                    )?;
                    let Some(key) = resolved else {
                        return Err(Diagnostic::new(
                            format!("unknown trait `{trait_name}`"),
                            block.trait_span,
                        ));
                    };
                    let definition = self.env.templates.traits[&key].clone();
                    Some((key, definition))
                }
                None => None,
            };
            if !block.type_params.is_empty() {
                self.register_generic_impl(block, trait_info)?;
                continue;
            }
            let target = self.env.resolve(&block.module, &block.target, &empty)?;
            if matches!(
                target,
                Ty::Unit | Ty::Never | Ty::Ref { .. } | Ty::Slice { .. }
            ) {
                return Err(Diagnostic::new(
                    format!(
                        "cannot implement methods for type `{}`",
                        self.env.type_name(target)
                    ),
                    block.target_span,
                ));
            }
            let target_name = self.env.type_name(target);
            if let Some((trait_key, _)) = &trait_info
                && self
                    .trait_impls
                    .iter()
                    .any(|entry| entry.trait_key == *trait_key && entry.target == target)
            {
                return Err(Diagnostic::new(
                    format!(
                        "duplicate implementation of trait `{trait_key}` for type `{target_name}`"
                    ),
                    block.trait_span,
                ));
            }
            let mut seen: BTreeMap<String, ()> = BTreeMap::new();
            for method in &block.methods {
                if seen.insert(method.name.clone(), ()).is_some() {
                    return Err(Diagnostic::new(
                        format!(
                            "method `{}` is defined more than once in this impl block",
                            method.name
                        ),
                        method.name_span,
                    ));
                }
            }

            // Effective methods: explicitly implemented methods in the block
            // plus trait methods with default bodies that the block omitted.
            let mut self_params: BTreeMap<String, Ty> = BTreeMap::new();
            self_params.insert(String::from("Self"), target);
            let mut effective_methods: Vec<(String, ImplMethod)> = Vec::new();
            if let Some((_, trait_def)) = &trait_info {
                for method in &block.methods {
                    let Some(trait_method) = trait_def
                        .methods
                        .iter()
                        .find(|candidate| candidate.name == method.name)
                    else {
                        return Err(Diagnostic::new(
                            format!(
                                "method `{}` is not declared in trait `{}`",
                                method.name, trait_def.name
                            ),
                            method.name_span,
                        ));
                    };
                    self.check_method_signature_matches(
                        &block.module,
                        method,
                        &trait_def.module,
                        trait_method,
                        &target_name,
                        &trait_def.name,
                        &self_params,
                    )?;
                    effective_methods.push((block.module.clone(), method.clone()));
                }
                for trait_method in &trait_def.methods {
                    if block
                        .methods
                        .iter()
                        .any(|candidate| candidate.name == trait_method.name)
                    {
                        continue;
                    }
                    match &trait_method.default_body {
                        Some(body) => {
                            effective_methods.push((
                                trait_def.module.clone(),
                                ImplMethod {
                                    name: trait_method.name.clone(),
                                    name_span: trait_method.name_span,
                                    lifetime_params: trait_method.lifetime_params.clone(),
                                    receiver: trait_method.receiver,
                                    params: trait_method.params.clone(),
                                    ret: trait_method.ret.clone(),
                                    body: body.clone(),
                                },
                            ));
                        }
                        None => {
                            return Err(Diagnostic::new(
                                format!(
                                    "missing method `{}` in `impl {} for {target_name}`",
                                    trait_method.name, trait_def.name
                                ),
                                block.target_span,
                            ));
                        }
                    }
                }
            } else {
                for method in &block.methods {
                    effective_methods.push((block.module.clone(), method.clone()));
                }
            }

            for (source_module, method) in &effective_methods {
                let display_name = match &trait_info {
                    Some((trait_key, _)) => {
                        format!("<{target_name} as {trait_key}>::{}", method.name)
                    }
                    None => format!("{target_name}::{}", method.name),
                };
                if self.method_entries.iter().any(|entry| {
                    entry.target == target
                        && entry.method == method.name
                        && entry.trait_key == trait_info.as_ref().map(|(key, _)| key.clone())
                }) {
                    return Err(Diagnostic::new(
                        format!(
                            "duplicate method `{}` for type `{target_name}`",
                            method.name
                        ),
                        method.name_span,
                    ));
                }
                let entry = self.register_method_function(
                    source_module,
                    trait_info.as_ref().map(|(key, _)| key.clone()),
                    target,
                    method,
                    &self_params,
                    display_name,
                )?;
                self.method_entries.push(entry);
            }
            if let Some((trait_key, _)) = trait_info {
                self.trait_impls.push(TraitImplEntry { trait_key, target });
            }
        }
        Ok(())
    }

    /// Builds and registers one concrete method or associated function:
    /// resolves its signature with the active type parameters (`Self` plus any
    /// impl generics), inserts it into `signatures`, and queues its synthetic
    /// function for body checking and code generation.
    #[allow(clippy::too_many_arguments)]
    fn register_method_function(
        &mut self,
        source_module: &str,
        trait_key: Option<String>,
        target: Ty,
        method: &ImplMethod,
        parameters: &BTreeMap<String, Ty>,
        display_name: String,
    ) -> Result<MethodEntry, Diagnostic> {
        let function_key = qualified_name(source_module, &display_name);
        let lifetimes = self.env.begin_signature_lifetimes(&method.lifetime_params);
        let has_self_receiver = matches!(
            method.receiver,
            Some(Receiver::Shared) | Some(Receiver::Mutable)
        );
        let receiver_ty = match method.receiver {
            Some(Receiver::Value) => Some(target),
            Some(Receiver::Shared) => Some(make_ref_type(
                &mut self.env.type_table,
                target,
                false,
                Region::Infer,
                method.name_span,
            )?),
            Some(Receiver::Mutable) => Some(make_ref_type(
                &mut self.env.type_table,
                target,
                true,
                Region::Infer,
                method.name_span,
            )?),
            None => None,
        };
        let mut param_types =
            Vec::with_capacity(method.params.len() + usize::from(receiver_ty.is_some()));
        if let Some(receiver_ty) = receiver_ty {
            param_types.push(receiver_ty);
        }
        for param in &method.params {
            let ty = self.env.resolve(source_module, &param.ty, parameters)?;
            if ty == Ty::Never {
                return Err(Diagnostic::new(
                    "the never type `!` cannot be used as a parameter type",
                    param.ty.span,
                ));
            }
            param_types.push(ty);
        }
        let mut ret = match &method.ret {
            Some(ty) => self.env.resolve(source_module, ty, parameters)?,
            None => Ty::Unit,
        };
        self.env.elide_lifetimes(
            &mut param_types,
            &mut ret,
            has_self_receiver,
            method.name_span,
        )?;
        self.env
            .finish_signature_lifetimes(&lifetimes, method.name_span)?;
        let signature = FnSig {
            params: param_types,
            ret,
            lifetimes,
        };
        if signature.argument_words() > MAX_ARGUMENT_WORDS {
            return Err(Diagnostic::new(
                format!(
                    "`{}` takes {} argument words; rustz supports at most {MAX_ARGUMENT_WORDS} (passed in registers)",
                    display_name,
                    signature.argument_words()
                ),
                method.name_span,
            ));
        }
        self.signatures.insert(function_key.clone(), signature);
        let mut params =
            Vec::with_capacity(method.params.len() + usize::from(method.receiver.is_some()));
        if method.receiver.is_some() {
            params.push(Param {
                name: String::from("self"),
                name_span: method.name_span,
                ty: TypeExpr::named("self", method.name_span),
            });
        }
        params.extend(method.params.iter().cloned());
        let function = FnDef {
            module: String::from(source_module),
            public: true,
            type_params: Vec::new(),
            lifetime_params: method.lifetime_params.clone(),
            name: display_name,
            name_span: method.name_span,
            params,
            ret: method.ret.clone(),
            body: method.body.clone(),
        };
        self.pending_functions.push_back(PendingFunction {
            function,
            type_params: parameters.clone(),
        });
        Ok(MethodEntry {
            target,
            trait_key,
            method: method.name.clone(),
            function_key,
            receiver: method.receiver,
        })
    }

    /// Finds the method implementation for `receiver_ty.method`: inherent
    /// methods take precedence; otherwise exactly one trait method must match.
    /// Generic `impl` templates are matched against `receiver_ty` and
    /// instantiated on demand.
    fn find_method(
        &mut self,
        receiver_ty: Ty,
        method: &str,
        span: Span,
    ) -> Result<Option<MethodEntry>, Diagnostic> {
        let mut inherent: Vec<MethodEntry> = Vec::new();
        let mut trait_matches: Vec<MethodEntry> = Vec::new();
        for entry in &self.method_entries {
            if entry.receiver.is_none() {
                continue;
            }
            if entry.target == receiver_ty && entry.method == method {
                if entry.trait_key.is_none() {
                    inherent.push(entry.clone());
                } else {
                    trait_matches.push(entry.clone());
                }
            }
        }
        let templates = self.generic_impls.clone();
        for template in &templates {
            let Some(receiver) = Self::template_method_receiver(template, method) else {
                continue;
            };
            if receiver.is_none() {
                continue;
            }
            let mut substitutions = BTreeMap::new();
            if !self.match_template_type(
                &template.module,
                &template.type_params,
                &template.target,
                receiver_ty,
                &mut substitutions,
            )? {
                continue;
            }
            if template
                .type_params
                .iter()
                .any(|param| !substitutions.contains_key(&param.name))
            {
                continue;
            }
            if !self.template_bounds_hold(
                &template.module,
                &template.type_params,
                &substitutions,
                span,
                0,
            )? {
                continue;
            }
            if let Some(entry) =
                self.instantiate_impl_method(template, method, receiver_ty, &substitutions, span)?
            {
                if entry.trait_key.is_none() {
                    inherent.push(entry);
                } else {
                    trait_matches.push(entry);
                }
            }
        }
        deduplicate_method_entries(&mut inherent);
        deduplicate_method_entries(&mut trait_matches);
        if !inherent.is_empty() {
            if inherent.len() > 1 {
                return Err(Diagnostic::new(
                    format!(
                        "multiple inherent methods define `{method}` for type `{}`",
                        self.type_name(receiver_ty)
                    ),
                    span,
                ));
            }
            return Ok(Some(inherent.remove(0)));
        }
        if trait_matches.len() > 1 {
            return Err(Diagnostic::new(
                format!(
                    "multiple trait implementations define method `{method}` for type `{}`",
                    self.type_name(receiver_ty)
                ),
                span,
            ));
        }
        Ok(trait_matches.into_iter().next())
    }

    /// Finds an associated function (`Type::function(...)`) with no receiver.
    fn find_associated_function(
        &mut self,
        target: Ty,
        method: &str,
        span: Span,
    ) -> Result<Option<MethodEntry>, Diagnostic> {
        let mut inherent: Vec<MethodEntry> = Vec::new();
        let mut trait_matches: Vec<MethodEntry> = Vec::new();
        for entry in &self.method_entries {
            if entry.receiver.is_some() {
                continue;
            }
            if entry.target == target && entry.method == method {
                if entry.trait_key.is_none() {
                    inherent.push(entry.clone());
                } else {
                    trait_matches.push(entry.clone());
                }
            }
        }
        let templates = self.generic_impls.clone();
        for template in &templates {
            let Some(receiver) = Self::template_method_receiver(template, method) else {
                continue;
            };
            if receiver.is_some() {
                continue;
            }
            let mut substitutions = BTreeMap::new();
            if !self.match_template_type(
                &template.module,
                &template.type_params,
                &template.target,
                target,
                &mut substitutions,
            )? {
                continue;
            }
            if template
                .type_params
                .iter()
                .any(|param| !substitutions.contains_key(&param.name))
            {
                continue;
            }
            if !self.template_bounds_hold(
                &template.module,
                &template.type_params,
                &substitutions,
                span,
                0,
            )? {
                continue;
            }
            if let Some(entry) =
                self.instantiate_impl_method(template, method, target, &substitutions, span)?
            {
                if entry.trait_key.is_none() {
                    inherent.push(entry);
                } else {
                    trait_matches.push(entry);
                }
            }
        }
        deduplicate_method_entries(&mut inherent);
        deduplicate_method_entries(&mut trait_matches);
        if !inherent.is_empty() {
            if inherent.len() > 1 {
                return Err(Diagnostic::new(
                    format!(
                        "multiple inherent associated functions define `{method}` for type `{}`",
                        self.type_name(target)
                    ),
                    span,
                ));
            }
            return Ok(Some(inherent.remove(0)));
        }
        if trait_matches.len() > 1 {
            return Err(Diagnostic::new(
                format!(
                    "multiple trait implementations define associated function `{method}` for type `{}`",
                    self.type_name(target)
                ),
                span,
            ));
        }
        Ok(trait_matches.into_iter().next())
    }

    /// Receiver kind of a method provided by a generic impl template, either
    /// explicitly or through a trait default body.
    fn template_method_receiver(
        template: &GenericImplTemplate,
        method: &str,
    ) -> Option<Option<Receiver>> {
        if let Some(explicit) = template.methods.iter().find(|m| m.name == method) {
            return Some(explicit.receiver);
        }
        if let Some((_, trait_def)) = &template.trait_info
            && let Some(trait_method) = trait_def.methods.iter().find(|m| m.name == method)
            && trait_method.default_body.is_some()
        {
            return Some(trait_method.receiver);
        }
        None
    }

    /// Validates and registers the concrete instance of one generic impl
    /// method (or associated function) for `target`.
    fn instantiate_impl_method(
        &mut self,
        template: &GenericImplTemplate,
        method_name: &str,
        target: Ty,
        substitutions: &BTreeMap<String, Ty>,
        span: Span,
    ) -> Result<Option<MethodEntry>, Diagnostic> {
        let (source_module, method) = if let Some(method) = template
            .methods
            .iter()
            .find(|method| method.name == method_name)
        {
            (template.module.clone(), method.clone())
        } else if let Some((_, trait_def)) = &template.trait_info
            && let Some(trait_method) = trait_def
                .methods
                .iter()
                .find(|method| method.name == method_name)
            && let Some(body) = &trait_method.default_body
        {
            (
                trait_def.module.clone(),
                ImplMethod {
                    name: trait_method.name.clone(),
                    name_span: trait_method.name_span,
                    lifetime_params: trait_method.lifetime_params.clone(),
                    receiver: trait_method.receiver,
                    params: trait_method.params.clone(),
                    ret: trait_method.ret.clone(),
                    body: body.clone(),
                },
            )
        } else {
            return Ok(None);
        };
        let target_name = self.env.type_name(target);
        let trait_key = template.trait_info.as_ref().map(|(key, _)| key.clone());
        let display_name = match &trait_key {
            Some(key) => format!("<{target_name} as {key}>::{}", method.name),
            None => format!("{target_name}::{}", method.name),
        };
        let function_key = qualified_name(&source_module, &display_name);
        if self.signatures.contains_key(&function_key) {
            return Ok(Some(MethodEntry {
                target,
                trait_key,
                method: method.name.clone(),
                function_key,
                receiver: method.receiver,
            }));
        }
        let mut parameters = substitutions.clone();
        parameters.insert(String::from("Self"), target);
        if let Some((_, trait_def)) = &template.trait_info
            && template.methods.iter().any(|m| m.name == method_name)
        {
            let trait_method = trait_def
                .methods
                .iter()
                .find(|m| m.name == method_name)
                .expect("trait method exists");
            self.check_method_signature_matches(
                &template.module,
                &method,
                &trait_def.module,
                trait_method,
                &target_name,
                &trait_def.name,
                &parameters,
            )?;
        }
        let entry = self.register_method_function(
            &source_module,
            trait_key,
            target,
            &method,
            &parameters,
            display_name,
        )?;
        let _ = span;
        Ok(Some(entry))
    }

    /// Registers a generic impl template after validating method names and
    /// trait-bound names.
    fn register_generic_impl(
        &mut self,
        block: &ImplBlock,
        trait_info: Option<(String, TraitDef)>,
    ) -> Result<(), Diagnostic> {
        let mut seen: BTreeMap<String, ()> = BTreeMap::new();
        for method in &block.methods {
            if seen.insert(method.name.clone(), ()).is_some() {
                return Err(Diagnostic::new(
                    format!(
                        "method `{}` is defined more than once in this impl block",
                        method.name
                    ),
                    method.name_span,
                ));
            }
        }
        if let Some((_, trait_def)) = &trait_info {
            for method in &block.methods {
                if !trait_def
                    .methods
                    .iter()
                    .any(|candidate| candidate.name == method.name)
                {
                    return Err(Diagnostic::new(
                        format!(
                            "method `{}` is not declared in trait `{}`",
                            method.name, trait_def.name
                        ),
                        method.name_span,
                    ));
                }
            }
            for trait_method in &trait_def.methods {
                if trait_method.default_body.is_none()
                    && !block
                        .methods
                        .iter()
                        .any(|candidate| candidate.name == trait_method.name)
                {
                    return Err(Diagnostic::new(
                        format!(
                            "missing method `{}` in `impl {} for ...`",
                            trait_method.name, trait_def.name
                        ),
                        block.target_span,
                    ));
                }
            }
        }
        for param in &block.type_params {
            for bound in &param.bounds {
                if self
                    .env
                    .names
                    .resolve_trait_path(&block.module, &bound.path, bound.span)?
                    .is_none()
                {
                    return Err(Diagnostic::new(
                        format!("unknown trait `{}`", bound.path),
                        bound.span,
                    ));
                }
            }
        }
        if let TypeExprKind::Named(name) = &block.target.kind
            && block.type_params.iter().any(|param| &param.name == name)
        {
            return Err(Diagnostic::new(
                "impl target cannot be a bare type parameter in rustz 0.1",
                block.target_span,
            ));
        }
        self.generic_impls.push(GenericImplTemplate {
            module: block.module.clone(),
            type_params: block.type_params.clone(),
            target: block.target.clone(),
            trait_info,
            methods: block.methods.clone(),
        });
        Ok(())
    }

    /// Attempts to match an impl target / generic type expression against a
    /// concrete type, binding template parameters. Returns `false` on mismatch
    /// (without diagnostics) so callers can search multiple templates.
    fn match_template_type(
        &mut self,
        module: &str,
        template_params: &[TypeParam],
        type_expr: &TypeExpr,
        actual: Ty,
        substitutions: &mut BTreeMap<String, Ty>,
    ) -> Result<bool, Diagnostic> {
        match &type_expr.kind {
            TypeExprKind::Named(name) => {
                if template_params.iter().any(|param| &param.name == name) {
                    return match substitutions.get(name) {
                        Some(existing) => Ok(*existing == actual),
                        None => {
                            if actual == Ty::Never {
                                Ok(false)
                            } else {
                                substitutions.insert(name.clone(), actual);
                                Ok(true)
                            }
                        }
                    };
                }
                let expected = self.env.resolve(module, type_expr, &BTreeMap::new())?;
                Ok(expected == actual)
            }
            TypeExprKind::Generic {
                path, arguments, ..
            } => {
                let Some(TypeName::Generic(template)) =
                    self.env
                        .names
                        .resolve_type_path(module, path, type_expr.span)?
                else {
                    let expected = self.env.resolve(module, type_expr, &BTreeMap::new())?;
                    return Ok(expected == actual);
                };
                let (template_arguments, concrete_template) = match actual {
                    Ty::Struct { index, .. } => {
                        self.env.ensure_struct(index as usize, type_expr.span)?;
                        let entry = &self.env.structs[index as usize];
                        (entry.type_arguments.clone(), entry.template.clone())
                    }
                    Ty::Enum { index, .. } => {
                        self.env.ensure_enum(index as usize, type_expr.span)?;
                        let entry = &self.env.enums[index as usize];
                        (entry.type_arguments.clone(), entry.template.clone())
                    }
                    _ => return Ok(false),
                };
                if concrete_template.as_deref() != Some(template.as_str())
                    || template_arguments.len() != arguments.len()
                {
                    return Ok(false);
                }
                for (argument, concrete) in arguments.iter().zip(&template_arguments) {
                    if !self.match_template_type(
                        module,
                        template_params,
                        argument,
                        *concrete,
                        substitutions,
                    )? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            TypeExprKind::Array { element, length } => {
                let Ty::Array {
                    element: actual_element,
                    length: actual_length,
                    ..
                } = actual
                else {
                    return Ok(false);
                };
                if *length != u64::from(actual_length) {
                    return Ok(false);
                }
                let actual_element_ty = self.env.type_table[actual_element as usize];
                self.match_template_type(
                    module,
                    template_params,
                    element,
                    actual_element_ty,
                    substitutions,
                )
            }
            TypeExprKind::Ref { mutable, inner, .. } => {
                let Ty::Ref {
                    inner: actual_inner,
                    mutable: actual_mutable,
                    ..
                } = actual
                else {
                    return Ok(false);
                };
                if *mutable != actual_mutable {
                    return Ok(false);
                }
                let actual_inner_ty = self.env.type_table[actual_inner as usize];
                self.match_template_type(
                    module,
                    template_params,
                    inner,
                    actual_inner_ty,
                    substitutions,
                )
            }
            TypeExprKind::Slice {
                mutable, element, ..
            } => {
                let Ty::Slice {
                    element: actual_element,
                    mutable: actual_mutable,
                    ..
                } = actual
                else {
                    return Ok(false);
                };
                if *mutable != actual_mutable {
                    return Ok(false);
                }
                let actual_element_ty = self.env.type_table[actual_element as usize];
                self.match_template_type(
                    module,
                    template_params,
                    element,
                    actual_element_ty,
                    substitutions,
                )
            }
            TypeExprKind::DynRef { .. } => {
                let expected = self.env.resolve(module, type_expr, &BTreeMap::new())?;
                Ok(expected == actual)
            }
        }
    }

    /// Checks trait bounds on a template's type parameters under
    /// `substitutions`; returns `false` when a bound is not satisfied.
    fn template_bounds_hold(
        &mut self,
        module: &str,
        type_params: &[TypeParam],
        substitutions: &BTreeMap<String, Ty>,
        span: Span,
        depth: u32,
    ) -> Result<bool, Diagnostic> {
        for param in type_params {
            let Some(argument) = substitutions.get(&param.name).copied() else {
                return Ok(false);
            };
            for bound in &param.bounds {
                let Some(trait_key) =
                    self.env
                        .names
                        .resolve_trait_path(module, &bound.path, bound.span)?
                else {
                    return Err(Diagnostic::new(
                        format!("unknown trait `{}`", bound.path),
                        bound.span,
                    ));
                };
                if !self.type_implements_trait(&trait_key, argument, span, depth + 1)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// True when a concrete or generic trait impl satisfies `ty: trait_key`.
    fn type_implements_trait(
        &mut self,
        trait_key: &str,
        ty: Ty,
        span: Span,
        depth: u32,
    ) -> Result<bool, Diagnostic> {
        if depth > 16 {
            return Ok(false);
        }
        if self
            .trait_impls
            .iter()
            .any(|entry| entry.trait_key == trait_key && entry.target == ty)
        {
            return Ok(true);
        }
        let templates = self.generic_impls.clone();
        for template in &templates {
            let Some((template_trait_key, _)) = &template.trait_info else {
                continue;
            };
            if template_trait_key != trait_key {
                continue;
            }
            let mut substitutions = BTreeMap::new();
            if !self.match_template_type(
                &template.module,
                &template.type_params,
                &template.target,
                ty,
                &mut substitutions,
            )? {
                continue;
            }
            if template
                .type_params
                .iter()
                .any(|param| !substitutions.contains_key(&param.name))
            {
                continue;
            }
            if self.template_bounds_hold(
                &template.module,
                &template.type_params,
                &substitutions,
                span,
                depth + 1,
            )? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Resolves a path used as the type prefix of an associated item
    /// (`Point::origin`, `Self::origin`, `T::origin`).
    fn resolve_type_prefix(&mut self, prefix: &str, span: Span) -> Result<Option<Ty>, Diagnostic> {
        if let Some(ty) = self.current_type_params.get(prefix) {
            return Ok(Some(*ty));
        }
        match self
            .env
            .names
            .resolve_type_path(&self.current_module, prefix, span)?
        {
            Some(TypeName::Concrete(type_ref)) => Ok(Some(
                self.env
                    .ensure_type_name(TypeName::Concrete(type_ref), span)?,
            )),
            Some(TypeName::Generic(_)) | None => Ok(None),
        }
    }

    /// Validates arguments for a resolved associated function call.
    fn invoke_associated_function(
        &mut self,
        entry: &MethodEntry,
        args: &mut [Expr],
        span: Span,
    ) -> Result<Ty, Diagnostic> {
        let signature = self.signatures[&entry.function_key].clone();
        if args.len() != signature.params.len() {
            return Err(Diagnostic::new(
                format!(
                    "`{}` takes {} argument(s) but {} were supplied",
                    entry.method,
                    signature.params.len(),
                    args.len()
                ),
                span,
            ));
        }
        for (argument, parameter_ty) in args.iter_mut().zip(&signature.params) {
            self.check_expr(argument, Some(*parameter_ty))?;
        }
        Ok(signature.ret)
    }

    /// Resolves a method call, validates receiver/arguments, and produces a
    /// `Call` replacement (or the built-in `.len()` lowering).
    fn check_method_call(
        &mut self,
        receiver: &mut Box<Expr>,
        method: &str,
        method_span: Span,
        args: &mut Vec<Expr>,
        replacement: &mut Option<ExprKind>,
        span: Span,
    ) -> Result<Ty, Diagnostic> {
        let receiver_span = receiver.span;
        // A method receiver is a place: auto-borrow/auto-deref reads it
        // without moving a mutable reference binding.
        let receiver_ty = if expr_is_place(receiver) {
            self.check_place_expr(receiver)?
        } else {
            self.check_expr(receiver, None)?
        };
        if matches!(receiver_ty, Ty::Dyn { .. }) {
            return self.check_dyn_method_call(
                receiver,
                method,
                method_span,
                args,
                replacement,
                span,
            );
        }

        // Look up the method on the receiver type, auto-dereferencing
        // references if necessary (e.g. `value.bump()` where `value: &mut T`).
        let mut deref_types: Vec<Ty> = Vec::new();
        let mut lookup_ty = receiver_ty;
        let entry = loop {
            if let Some(entry) = self.find_method(lookup_ty, method, method_span)? {
                break Some(entry);
            }
            if let Ty::Ref { inner, .. } = lookup_ty {
                let inner_ty = self.env.type_table[inner as usize];
                deref_types.push(inner_ty);
                lookup_ty = inner_ty;
            } else {
                break None;
            }
        };
        let Some(entry) = entry else {
            if method == "len"
                && args.is_empty()
                && matches!(receiver_ty, Ty::Array { .. } | Ty::Slice { .. } | Ty::Str)
            {
                let old_receiver =
                    core::mem::replace(receiver, Box::new(Expr::new(ExprKind::Int(0), span)));
                *replacement = Some(ExprKind::Len { base: old_receiver });
                return Ok(Ty::Int(IntType::Usize));
            }
            if method == "len" && args.is_empty() {
                return Err(Diagnostic::new(
                    format!(
                        "`.len()` is only supported on arrays, slices, and `str`, found `{}`",
                        self.type_name(receiver_ty)
                    ),
                    method_span,
                ));
            }
            return Err(Diagnostic::new(
                format!(
                    "no method named `{method}` found for type `{}`",
                    self.type_name(receiver_ty)
                ),
                method_span,
            ));
        };

        let signature = self.signatures[&entry.function_key].clone();
        if args.len() + 1 != signature.params.len() {
            return Err(Diagnostic::new(
                format!(
                    "`{method}` takes {} argument(s) but {} were supplied",
                    signature.params.len() - 1,
                    args.len()
                ),
                span,
            ));
        }
        let mut arg_tys = Vec::with_capacity(args.len());
        for (argument, parameter_ty) in args.iter_mut().zip(&signature.params[1..]) {
            let deferred = self.ty_has_nested_named_region(*parameter_ty);
            let argument_ty = self.check_call_argument(
                argument,
                if deferred {
                    None
                } else {
                    Some(erase_top_region(*parameter_ty))
                },
                is_mut_borrow_ty(*parameter_ty),
                span,
            )?;
            arg_tys.push(argument_ty);
        }
        let expected_receiver = signature.params[0];
        let depth = deref_types.len();
        let old_receiver =
            core::mem::replace(receiver, Box::new(Expr::new(ExprKind::Int(0), span)));
        let mut node = *old_receiver;
        let receiver_kind = entry
            .receiver
            .expect("find_method returns only receiver methods");
        match receiver_kind {
            Receiver::Value => {
                if depth == 0 {
                    self.expect_type(receiver_ty, expected_receiver, receiver_span)?;
                } else {
                    for ty in deref_types.iter().take(depth) {
                        let mut deref = Expr::new(
                            ExprKind::Deref {
                                expr: Box::new(node),
                            },
                            receiver_span,
                        );
                        deref.ty = *ty;
                        node = deref;
                    }
                    if !types_compatible_ignoring_region(node.ty, expected_receiver) {
                        return Err(Diagnostic::new(
                            format!(
                                "expected `{}`, found `{}`",
                                self.type_name(expected_receiver),
                                self.type_name(node.ty)
                            ),
                            receiver_span,
                        ));
                    }
                }
            }
            Receiver::Shared | Receiver::Mutable => {
                let expected_mutable = receiver_kind == Receiver::Mutable;
                if depth == 0 {
                    if types_compatible_ignoring_region(receiver_ty, expected_receiver) {
                        // Already the required reference.
                    } else if receiver_ty == entry.target {
                        if expected_mutable {
                            self.check_place_mutability(&node).map_err(|failure| {
                                self.mutable_reference_error(failure, receiver_span)
                            })?;
                        }
                        let receiver_node_span = node.span;
                        // The synthesized borrow carries the place's real
                        // region and the receiver's actual type so call-site
                        // lifetime binding sees concrete regions, not the
                        // signature's named ones.
                        let place_region = self.borrow_region(&node);
                        let mut borrowed = Expr::new(
                            ExprKind::Ref {
                                mutable: expected_mutable,
                                expr: Box::new(node),
                            },
                            receiver_node_span,
                        );
                        borrowed.ty = make_ref_type(
                            &mut self.env.type_table,
                            receiver_ty,
                            expected_mutable,
                            place_region,
                            receiver_node_span,
                        )?;
                        node = borrowed;
                    } else {
                        return Err(Diagnostic::new(
                            format!(
                                "expected `{}`, found `{}`",
                                self.type_name(expected_receiver),
                                self.type_name(receiver_ty)
                            ),
                            receiver_span,
                        ));
                    }
                } else {
                    // Strip `depth - 1` reference layers to reach a reference
                    // to the target type; the remaining reference must have the
                    // required mutability.
                    let derefs_needed = depth - 1;
                    for ty in deref_types.iter().take(derefs_needed) {
                        let mut deref = Expr::new(
                            ExprKind::Deref {
                                expr: Box::new(node),
                            },
                            receiver_span,
                        );
                        deref.ty = *ty;
                        node = deref;
                    }
                    let final_ty = node.ty;
                    match (expected_mutable, final_ty) {
                        (true, Ty::Ref { mutable: true, .. }) => {}
                        (true, Ty::Ref { mutable: false, .. }) => {
                            return Err(Diagnostic::new(
                                "cannot call a `&mut self` method through an immutable reference",
                                receiver_span,
                            ));
                        }
                        (false, Ty::Ref { .. }) => {}
                        _ => {
                            return Err(Diagnostic::new(
                                format!(
                                    "expected `{}`, found `{}`",
                                    self.type_name(expected_receiver),
                                    self.type_name(final_ty)
                                ),
                                receiver_span,
                            ));
                        }
                    }
                }
            }
        }

        // Bind the method's lifetime regions structurally: the receiver
        // occupies `params[0]` and each argument binds its parameter's
        // regions, including regions nested inside aggregate arguments.
        let mut bindings: BTreeMap<u32, Region> = BTreeMap::new();
        self.bind_regions_deep(signature.params[0], node.ty, &mut bindings, span)?;
        for (parameter_ty, argument_ty) in signature.params[1..].iter().zip(&arg_tys) {
            self.bind_regions_deep(*parameter_ty, *argument_ty, &mut bindings, span)?;
        }
        for (argument, parameter_ty) in args.iter_mut().zip(&signature.params[1..]) {
            if self.ty_has_nested_named_region(*parameter_ty) {
                let concrete = self.substitute_regions_deep(*parameter_ty, &bindings, span)?;
                self.coerce_checked_value(argument, concrete)?;
            }
        }
        let ret = self.substitute_regions_deep(signature.ret, &bindings, span)?;

        let old_args = core::mem::take(args);
        let mut call_args = Vec::with_capacity(1 + old_args.len());
        call_args.push(node);
        call_args.extend(old_args);
        *replacement = Some(ExprKind::Call {
            callee: entry.function_key.clone(),
            args: call_args,
        });
        Ok(ret)
    }

    /// Validates a `__format(fd, "fmt", args...)` call: the format string must
    /// be a string literal, placeholders must match the supported specs, and
    /// placeholder count and argument types must agree.
    fn check_format_call(&mut self, args: &mut [Expr], span: Span) -> Result<Ty, Diagnostic> {
        if args.len() < 2 {
            return Err(Diagnostic::new(
                "`__format` needs at least 2 arguments (descriptor and format string)",
                span,
            ));
        }
        self.check_expr(&mut args[0], Some(Ty::I64))?;
        self.check_expr(&mut args[1], Some(Ty::Str))?;
        let format_text = match &args[1].kind {
            ExprKind::Str(text) => text.clone(),
            _ => {
                return Err(Diagnostic::new(
                    "format string must be a string literal",
                    args[1].span,
                ));
            }
        };
        let segments = parse_format_string(&format_text).map_err(|message| {
            Diagnostic::new(format!("invalid format string: {message}"), args[1].span)
        })?;
        let placeholder_count = segments
            .iter()
            .filter(|segment| matches!(segment, FormatSegment::Placeholder(_)))
            .count();
        let provided = args.len() - 2;
        if placeholder_count != provided {
            return Err(Diagnostic::new(
                format!(
                    "format string expects {placeholder_count} argument(s) but {provided} were supplied"
                ),
                span,
            ));
        }
        let mut placeholder_index = 0usize;
        for segment in &segments {
            let FormatSegment::Placeholder(spec) = segment else {
                continue;
            };
            let argument = &mut args[2 + placeholder_index];
            let ty = self.check_expr(argument, None)?;
            match spec {
                FormatSpec::Display => {
                    if !matches!(ty, Ty::Int(_) | Ty::Bool | Ty::Str | Ty::Never) {
                        return Err(Diagnostic::new(
                            format!(
                                "cannot format value of type `{}` with `{{}}`",
                                self.type_name(ty)
                            ),
                            argument.span,
                        ));
                    }
                }
                _ => {
                    if !matches!(ty, Ty::Int(_) | Ty::Never) {
                        return Err(Diagnostic::new(
                            format!(
                                "`{}` requires an integer argument, found `{}`",
                                spec.text(),
                                self.type_name(ty)
                            ),
                            argument.span,
                        ));
                    }
                }
            }
            placeholder_index += 1;
        }
        Ok(Ty::Unit)
    }

    /// Resolves the concrete function key for method `method_name` of
    /// `trait_key` implemented for `target`.
    fn resolve_trait_method_function(
        &mut self,
        trait_key: &str,
        target: Ty,
        method_name: &str,
        span: Span,
    ) -> Result<Option<String>, Diagnostic> {
        let mut matches: Vec<String> = Vec::new();
        for entry in &self.method_entries {
            if entry.receiver.is_some()
                && entry.target == target
                && entry.method == method_name
                && entry.trait_key.as_deref() == Some(trait_key)
            {
                matches.push(entry.function_key.clone());
            }
        }
        let templates = self.generic_impls.clone();
        for template in &templates {
            let Some((template_trait_key, _)) = &template.trait_info else {
                continue;
            };
            if template_trait_key != trait_key {
                continue;
            }
            if Self::template_method_receiver(template, method_name).is_none() {
                continue;
            }
            let mut substitutions = BTreeMap::new();
            if !self.match_template_type(
                &template.module,
                &template.type_params,
                &template.target,
                target,
                &mut substitutions,
            )? {
                continue;
            }
            if template
                .type_params
                .iter()
                .any(|param| !substitutions.contains_key(&param.name))
            {
                continue;
            }
            if !self.template_bounds_hold(
                &template.module,
                &template.type_params,
                &substitutions,
                span,
                0,
            )? {
                continue;
            }
            if let Some(entry) =
                self.instantiate_impl_method(template, method_name, target, &substitutions, span)?
                && entry.receiver.is_some()
            {
                matches.push(entry.function_key);
            }
        }
        matches.sort();
        matches.dedup();
        if matches.len() > 1 {
            return Err(Diagnostic::new(
                format!(
                    "multiple trait implementations define method `{method_name}` for type `{}`",
                    self.type_name(target)
                ),
                span,
            ));
        }
        Ok(matches.into_iter().next())
    }

    fn resolve_vtable_methods(
        &mut self,
        trait_key: &str,
        target: Ty,
        span: Span,
    ) -> Result<Vec<String>, Diagnostic> {
        let trait_def = self.env.templates.traits[trait_key].clone();
        let mut methods = Vec::with_capacity(trait_def.methods.len());
        for method in &trait_def.methods {
            match self.resolve_trait_method_function(trait_key, target, &method.name, span)? {
                Some(function_key) => methods.push(function_key),
                None => {
                    return Err(Diagnostic::new(
                        format!(
                            "type `{}` does not implement trait `{trait_key}`",
                            self.type_name(target)
                        ),
                        span,
                    ));
                }
            }
        }
        Ok(methods)
    }

    /// Resolves a method call on `&dyn Trait` / `&mut dyn Trait` to a dynamic
    /// vtable call.
    fn check_dyn_method_call(
        &mut self,
        receiver: &mut Box<Expr>,
        method: &str,
        method_span: Span,
        args: &mut Vec<Expr>,
        replacement: &mut Option<ExprKind>,
        span: Span,
    ) -> Result<Ty, Diagnostic> {
        let Ty::Dyn {
            trait_index,
            mutable,
            ..
        } = receiver.ty
        else {
            unreachable!("caller checked for a trait-object receiver")
        };
        let trait_key = self.env.trait_keys[trait_index as usize].clone();
        let trait_def = self.env.templates.traits[&trait_key].clone();
        let Some(method_index) = trait_def
            .methods
            .iter()
            .position(|candidate| candidate.name == method)
        else {
            return Err(Diagnostic::new(
                format!("no method named `{method}` found for trait object `{trait_key}`"),
                method_span,
            ));
        };
        let signature = &trait_def.methods[method_index];
        match signature.receiver {
            Some(Receiver::Mutable) if !mutable => {
                return Err(Diagnostic::new(
                    format!("cannot call a `&mut self` method through a shared `&dyn {trait_key}`"),
                    method_span,
                ));
            }
            Some(Receiver::Shared) | Some(Receiver::Mutable) => {}
            _ => unreachable!("object safety was checked when resolving `&dyn`"),
        }
        if args.len() != signature.params.len() {
            return Err(Diagnostic::new(
                format!(
                    "`{method}` takes {} argument(s) but {} were supplied",
                    signature.params.len(),
                    args.len()
                ),
                span,
            ));
        }
        // Resolve the trait method signature under its own lifetime
        // parameters. The dyn receiver's region stands in for the `&self`
        // region so elided returns adopt it, then call-site binding
        // substitutes the concrete region.
        let saved_lifetimes = core::mem::take(&mut self.env.current_lifetimes);
        self.env.used_regions.clear();
        let lifetimes = self
            .env
            .begin_signature_lifetimes(&signature.lifetime_params);
        let empty: BTreeMap<String, Ty> = BTreeMap::new();
        let mut param_tys = Vec::with_capacity(signature.params.len() + 1);
        if matches!(
            signature.receiver,
            Some(Receiver::Shared) | Some(Receiver::Mutable)
        ) {
            // A synthetic `&self` parameter with an elided region lets
            // elision assign it a fresh named region, which the receiver's
            // concrete region then binds — mirroring `register_method_function`.
            let self_mutable = signature.receiver == Some(Receiver::Mutable);
            param_tys.push(Ty::Dyn {
                trait_index,
                mutable: self_mutable,
                region: Region::Infer,
            });
        }
        for param in &signature.params {
            param_tys.push(self.env.resolve(&trait_def.module, &param.ty, &empty)?);
        }
        let mut ret = match &signature.ret {
            Some(ty) => self.env.resolve(&trait_def.module, ty, &empty)?,
            None => Ty::Unit,
        };
        self.env.elide_lifetimes(
            &mut param_tys,
            &mut ret,
            matches!(
                signature.receiver,
                Some(Receiver::Shared) | Some(Receiver::Mutable)
            ),
            span,
        )?;
        self.env
            .finish_signature_lifetimes(&lifetimes, method_span)?;
        self.env.current_lifetimes = saved_lifetimes;
        let mut bindings: BTreeMap<u32, Region> = BTreeMap::new();
        // The receiver binds `params[0]` when the method has a `self`
        // receiver; its region is already concrete.
        let arg_iter = args.iter_mut();
        let mut param_iter = param_tys.iter();
        let has_self = matches!(
            signature.receiver,
            Some(Receiver::Shared) | Some(Receiver::Mutable)
        );
        if has_self {
            let self_param = param_iter.next().expect("synthetic self param");
            self.bind_regions_deep(*self_param, receiver.ty, &mut bindings, span)?;
        }
        let mut arg_tys = Vec::with_capacity(param_tys.len());
        for (argument, parameter_ty) in arg_iter.zip(param_iter) {
            let deferred = self.ty_has_nested_named_region(*parameter_ty);
            let argument_ty = self.check_call_argument(
                argument,
                if deferred {
                    None
                } else {
                    Some(erase_top_region(*parameter_ty))
                },
                is_mut_borrow_ty(*parameter_ty),
                span,
            )?;
            arg_tys.push(argument_ty);
        }
        for (parameter_ty, argument_ty) in
            param_tys.iter().skip(usize::from(has_self)).zip(&arg_tys)
        {
            self.bind_regions_deep(*parameter_ty, *argument_ty, &mut bindings, span)?;
        }
        for (argument, parameter_ty) in args
            .iter_mut()
            .zip(param_tys.iter().skip(usize::from(has_self)))
        {
            if self.ty_has_nested_named_region(*parameter_ty) {
                let concrete = self.substitute_regions_deep(*parameter_ty, &bindings, span)?;
                self.coerce_checked_value(argument, concrete)?;
            }
        }
        let ret = self.substitute_regions_deep(ret, &bindings, span)?;
        let old_receiver =
            core::mem::replace(receiver, Box::new(Expr::new(ExprKind::Int(0), span)));
        let old_args = core::mem::take(args);
        *replacement = Some(ExprKind::DynCall {
            receiver: old_receiver,
            method_index: method_index as u32,
            args: old_args,
        });
        Ok(ret)
    }

    fn check_statement(&mut self, statement: &mut Stmt) -> Result<Flow, Diagnostic> {
        match statement {
            Stmt::Let {
                name,
                name_span,
                mutable,
                ty,
                init,
            } => {
                let declared = match ty {
                    Some(ty) => {
                        let declared = self.resolve_type(ty)?;
                        if declared == Ty::Never {
                            return Err(Diagnostic::new(
                                "the never type `!` cannot be used as a variable type",
                                ty.span,
                            ));
                        }
                        Some(declared)
                    }
                    None => None,
                };
                let loans_start = self.loans.len();
                let moved_before = self.moved_places.clone();
                let init_result = self.check_expr(init, declared);
                let init_ty = init_result?;
                // A value that may contain borrows — a borrow itself or an
                // aggregate storing one — may store its loans in the new
                // binding: promote the surviving statement loans to
                // scope-region loans held by `name`.
                if self.ty_may_contain_borrow(init_ty) {
                    self.promote_loans(loans_start, self.scopes.len());
                }
                let mut resolved = declared.unwrap_or(init_ty);
                // An elided region in a `let` annotation adopts the
                // initializer's region.
                if let Some(region) = top_region_mut(&mut resolved)
                    && *region == Region::Infer
                {
                    *region = top_region(init_ty).unwrap_or(Region::Temp);
                }
                let id = self.next_var_id;
                self.next_var_id += 1;
                let scope = self.scopes.last_mut().expect("a scope is open");
                if scope
                    .insert(
                        name.clone(),
                        Var {
                            ty: resolved,
                            mutable: *mutable,
                            id,
                        },
                    )
                    .is_some()
                {
                    return Err(Diagnostic::new(
                        format!("`{name}` is already defined in this scope"),
                        *name_span,
                    ));
                }
                // Loans created while checking this initializer belong to the
                // new binding; recording the holder lets them expire at the
                // binding's last use. This intentionally overwrites holders
                // set by nested `let`s: a reference flowing out through a
                // block or match arm is held by the outer binding.
                for loan in &mut self.loans[loans_start..] {
                    if loan.region == LoanRegion::Scope {
                        loan.holder = Some(name.clone());
                    }
                }
                // `let r2 = r1` copies the reference value, so every loan held
                // by `r1` gains `r2` as an additional holder. Aggregates that
                // may contain borrows propagate the same way.
                if self.ty_may_contain_borrow(resolved)
                    && let ExprKind::Var(source) = &init.kind
                {
                    let source = source.clone();
                    let extra: Vec<Loan> = self
                        .loans
                        .iter()
                        .filter(|loan| {
                            loan.region == LoanRegion::Scope
                                && loan.holder.as_deref() == Some(source.as_str())
                        })
                        .cloned()
                        .map(|mut loan| {
                            loan.holder = Some(name.clone());
                            loan
                        })
                        .collect();
                    self.loans.extend(extra);
                }
                // A mutable reference moved into the initializer (for
                // example into an aggregate field) transfers its held loans
                // to the new binding.
                self.reholder_moved_loans(&moved_before, Some(name.as_str()));
                Ok(Flow::FallsThrough)
            }
            Stmt::Assign { target, value } => {
                let target_ty = self.check_assign_target(target)?;
                let target_holder = self.place_root(target).map(|(_, name)| name);
                // A value that may contain borrows — a borrow itself or an
                // aggregate storing one — may store its loans beyond the
                // statement; surviving loans from the value are promoted to
                // scope-region loans at function depth, held by the target's
                // root binding when it has one.
                let loans_start = self.loans.len();
                let moved_before = self.moved_places.clone();
                let value_ty = self.check_expr(value, Some(target_ty))?;
                if self.ty_may_contain_borrow(value_ty) {
                    self.promote_loans(loans_start, 1);
                }
                if self.ty_may_contain_borrow(value_ty)
                    && let Some(holder) = &target_holder
                {
                    for loan in &mut self.loans[loans_start..] {
                        if loan.region == LoanRegion::Scope {
                            loan.holder = Some(holder.clone());
                        }
                    }
                }
                // `target = source` copies the value, so every loan held by
                // `source` gains `target` as an additional holder — mirroring
                // `let target = source`.
                if self.ty_may_contain_borrow(value_ty)
                    && let ExprKind::Var(source) = &value.kind
                    && let ExprKind::Var(holder) = &target.kind
                {
                    let source = source.clone();
                    let holder = holder.clone();
                    let extra: Vec<Loan> = self
                        .loans
                        .iter()
                        .filter(|loan| {
                            loan.region == LoanRegion::Scope
                                && loan.holder.as_deref() == Some(source.as_str())
                        })
                        .cloned()
                        .map(|mut loan| {
                            loan.holder = Some(holder.clone());
                            loan
                        })
                        .collect();
                    self.loans.extend(extra);
                }
                // A mutable reference moved into the assigned value transfers
                // its held loans to the target's root binding.
                self.reholder_moved_loans(&moved_before, target_holder.as_deref());
                // Assigning to a place reinitializes it and any moved
                // sub-places.
                self.clear_moved_place(target);
                Ok(Flow::FallsThrough)
            }
            Stmt::If {
                condition,
                then_block,
                else_block,
            } => {
                self.check_expr(condition, Some(Ty::Bool))?;
                let then_flow = self.check_block(then_block)?;
                let else_flow = match else_block {
                    Some(block) => self.check_block(block)?,
                    None => Flow::FallsThrough,
                };
                Ok(
                    if then_flow == Flow::Diverges && else_flow == Flow::Diverges {
                        Flow::Diverges
                    } else {
                        Flow::FallsThrough
                    },
                )
            }
            Stmt::IfLet {
                pattern,
                scrutinee,
                then_block,
                else_block,
            } => {
                let scrutinee_ty = self.check_expr(scrutinee, None)?;
                self.ensure_matchable(scrutinee_ty, scrutinee.span)?;
                let mut bindings = Vec::new();
                let mut seen = BTreeMap::new();
                self.check_pattern(pattern, scrutinee_ty, &mut bindings, &mut seen)?;
                self.push_scope();
                {
                    let scope = self.scopes.last_mut().expect("a scope is open");
                    for (name, ty) in &bindings {
                        let id = self.next_var_id;
                        self.next_var_id += 1;
                        scope.insert(
                            name.clone(),
                            Var {
                                ty: *ty,
                                mutable: false,
                                id,
                            },
                        );
                    }
                }
                let then_flow = self.check_block(then_block)?;
                self.pop_scope();
                let else_flow = match else_block {
                    Some(block) => self.check_block(block)?,
                    None => Flow::FallsThrough,
                };
                Ok(
                    if then_flow == Flow::Diverges && else_flow == Flow::Diverges {
                        Flow::Diverges
                    } else {
                        Flow::FallsThrough
                    },
                )
            }
            Stmt::While { condition, body } => {
                self.check_expr(condition, Some(Ty::Bool))?;
                self.loop_stack.push(false);
                self.check_block(body)?;
                self.loop_stack.pop();
                Ok(Flow::FallsThrough)
            }
            Stmt::WhileLet {
                pattern,
                scrutinee,
                body,
            } => {
                let scrutinee_ty = self.check_expr(scrutinee, None)?;
                self.ensure_matchable(scrutinee_ty, scrutinee.span)?;
                let mut bindings = Vec::new();
                let mut seen = BTreeMap::new();
                self.check_pattern(pattern, scrutinee_ty, &mut bindings, &mut seen)?;
                self.push_scope();
                {
                    let scope = self.scopes.last_mut().expect("a scope is open");
                    for (name, ty) in &bindings {
                        let id = self.next_var_id;
                        self.next_var_id += 1;
                        scope.insert(
                            name.clone(),
                            Var {
                                ty: *ty,
                                mutable: false,
                                id,
                            },
                        );
                    }
                }
                self.loop_stack.push(false);
                self.check_block(body)?;
                self.loop_stack.pop();
                self.pop_scope();
                Ok(Flow::FallsThrough)
            }
            Stmt::For {
                name,
                start,
                end,
                body,
                ..
            } => {
                let (start_ty, end_ty) = if is_literal_expr(start) && !is_literal_expr(end) {
                    let end_ty = self.check_expr(end, None)?;
                    if !matches!(end_ty, Ty::Int(_)) {
                        return Err(Diagnostic::new(
                            format!(
                                "`for` range bounds must be integers, found `{}`",
                                self.type_name(end_ty)
                            ),
                            end.span,
                        ));
                    }
                    let start_ty = self.check_expr(start, Some(end_ty))?;
                    (start_ty, end_ty)
                } else {
                    let start_ty = self.check_expr(start, None)?;
                    if !matches!(start_ty, Ty::Int(_)) {
                        return Err(Diagnostic::new(
                            format!(
                                "`for` range bounds must be integers, found `{}`",
                                self.type_name(start_ty)
                            ),
                            start.span,
                        ));
                    }
                    let end_ty = self.check_expr(end, Some(start_ty))?;
                    (start_ty, end_ty)
                };
                let Ty::Int(loop_int) = start_ty else {
                    unreachable!("range bound type was checked above")
                };
                let _ = end_ty;
                let loop_ty = Ty::Int(loop_int);
                self.loop_stack.push(false);
                self.push_scope();
                if name != "_" {
                    let id = self.next_var_id;
                    self.next_var_id += 1;
                    self.scopes.last_mut().expect("a scope is open").insert(
                        name.clone(),
                        Var {
                            ty: loop_ty,
                            mutable: false,
                            id,
                        },
                    );
                }
                self.check_block(body)?;
                self.pop_scope();
                self.loop_stack.pop();
                Ok(Flow::FallsThrough)
            }
            Stmt::Loop { body } => {
                self.loop_stack.push(false);
                self.check_block(body)?;
                let has_break = self.loop_stack.pop().expect("loop stack is balanced");
                // A `loop` with no `break` statement for it never exits,
                // regardless of whether its body falls through.
                Ok(if has_break {
                    Flow::FallsThrough
                } else {
                    Flow::Diverges
                })
            }
            Stmt::Break { span } => {
                let Some(last) = self.loop_stack.last_mut() else {
                    return Err(Diagnostic::new("`break` outside of a loop", *span));
                };
                *last = true;
                Ok(Flow::Diverges)
            }
            Stmt::Continue { span } => {
                if self.loop_stack.is_empty() {
                    return Err(Diagnostic::new("`continue` outside of a loop", *span));
                }
                Ok(Flow::Diverges)
            }
            Stmt::Return {
                value,
                span: return_span,
            } => {
                match value {
                    Some(expr) => {
                        // Check against the return type with its top-level
                        // region erased so expected-type inference still
                        // applies, then enforce the region separately: a
                        // returned reference to a local or temporary gets a
                        // dedicated diagnostic.
                        let erased_ret = set_top_region(self.current_ret, Region::Infer);
                        let value_ty = self.check_expr(expr, Some(erased_ret))?;
                        if value_ty != Ty::Never
                            && let Some((value_region, _, _)) =
                                same_borrow_shape(value_ty, self.current_ret)
                        {
                            match value_region {
                                Region::Local => {
                                    return Err(Diagnostic::new(
                                        "cannot return a reference to a local variable",
                                        expr.span,
                                    ));
                                }
                                Region::Temp => {
                                    return Err(Diagnostic::new(
                                        "cannot return a reference to a temporary value",
                                        expr.span,
                                    ));
                                }
                                _ => {}
                            }
                            self.expect_type(value_ty, self.current_ret, expr.span)?;
                        }
                    }
                    None => {
                        if self.current_ret != Ty::Unit {
                            return Err(Diagnostic::new(
                                format!(
                                    "`return` without a value in a function returning `{}`",
                                    self.type_name(self.current_ret)
                                ),
                                *return_span,
                            ));
                        }
                    }
                }
                Ok(Flow::Diverges)
            }
            Stmt::Expr { expr } => {
                let ty = self.check_expr(expr, None)?;
                match ty {
                    Ty::Never => Ok(Flow::Diverges),
                    Ty::Struct { .. } => Err(Diagnostic::new(
                        "struct values cannot be discarded; bind them with `let`",
                        expr.span,
                    )),
                    _ => Ok(Flow::FallsThrough),
                }
            }
        }
    }

    /// Validates an assignment target (a mutable local, `static mut`, a field
    /// or element place, or a dereference of a mutable reference) and returns
    /// its type.
    fn check_assign_target(&mut self, target: &mut Expr) -> Result<Ty, Diagnostic> {
        let ty = match &mut target.kind {
            ExprKind::Var(name) => {
                if let Some(var) = self.lookup_local(name) {
                    if !var.mutable {
                        return Err(Diagnostic::new(
                            format!(
                                "cannot assign to immutable variable `{name}`; declare it with `let mut`"
                            ),
                            target.span,
                        ));
                    }
                    var.ty
                } else {
                    match self.env.names.resolve_value_path(
                        &self.current_module,
                        name,
                        target.span,
                    )? {
                        Some(ValueTarget::Item(canonical)) => {
                            let Some(item) = self.items.get(&canonical) else {
                                return Err(Diagnostic::new(
                                    format!("`{name}` is used before it is defined"),
                                    target.span,
                                ));
                            };
                            if item.kind != ItemKind::StaticMut {
                                let description = if item.kind == ItemKind::Const {
                                    "constant"
                                } else {
                                    "immutable static"
                                };
                                return Err(Diagnostic::new(
                                    format!(
                                        "cannot assign to {description} `{name}`; declare it with `static mut`"
                                    ),
                                    target.span,
                                ));
                            }
                            let ty = item.ty;
                            *name = canonical;
                            ty
                        }
                        Some(_) => {
                            return Err(Diagnostic::new(
                                format!("cannot assign to `{name}`"),
                                target.span,
                            ));
                        }
                        None => {
                            return Err(Diagnostic::new(
                                format!("unknown variable `{name}`"),
                                target.span,
                            ));
                        }
                    }
                }
            }
            ExprKind::Field { .. } | ExprKind::Index { .. } | ExprKind::Deref { .. } => {
                self.assign_target_depth += 1;
                let result = self.check_expr(target, None);
                self.assign_target_depth -= 1;
                let ty = result?;
                self.check_place_mutability(target).map_err(|failure| {
                    self.assignment_mutability_error(&target.kind, failure, target.span)
                })?;
                ty
            }
            _ => {
                return Err(Diagnostic::new("invalid assignment target", target.span));
            }
        };
        if let Some((root, name)) = self.place_root(target) {
            self.check_borrow_use(&root, &name, true, target.span)?;
        }
        target.ty = ty;
        Ok(ty)
    }

    fn assignment_mutability_error(
        &self,
        target_kind: &ExprKind,
        failure: PlaceMutabilityError,
        span: Span,
    ) -> Diagnostic {
        match failure {
            PlaceMutabilityError::ImmutableVariable(root) => {
                let description = match target_kind {
                    ExprKind::Field { .. } => "a field",
                    ExprKind::Index { .. } => "an element",
                    _ => "a value",
                };
                Diagnostic::new(
                    format!(
                        "cannot assign to {description} of immutable variable `{root}`; declare it with `let mut`"
                    ),
                    span,
                )
            }
            PlaceMutabilityError::ImmutableItem(description, name) => Diagnostic::new(
                format!("cannot assign to {description} `{name}`; declare it with `static mut`"),
                span,
            ),
            PlaceMutabilityError::ImmutableReference => {
                Diagnostic::new("cannot assign through an immutable reference", span)
            }
            PlaceMutabilityError::ImmutableSlice => {
                Diagnostic::new("cannot assign through an immutable slice", span)
            }
            PlaceMutabilityError::NotPlace => Diagnostic::new("cannot assign to this place", span),
        }
    }

    fn mutable_reference_error(&self, failure: PlaceMutabilityError, span: Span) -> Diagnostic {
        match failure {
            PlaceMutabilityError::ImmutableVariable(root) => Diagnostic::new(
                format!(
                    "cannot take a mutable reference to immutable variable `{root}`; declare it with `let mut`"
                ),
                span,
            ),
            PlaceMutabilityError::ImmutableItem(description, name) => Diagnostic::new(
                format!("cannot take a mutable reference to {description} `{name}`"),
                span,
            ),
            PlaceMutabilityError::ImmutableReference => Diagnostic::new(
                "cannot take a mutable reference through an immutable reference",
                span,
            ),
            PlaceMutabilityError::ImmutableSlice => Diagnostic::new(
                "cannot take a mutable reference into an immutable slice",
                span,
            ),
            PlaceMutabilityError::NotPlace => Diagnostic::new(
                "cannot take a mutable reference to a temporary value",
                span,
            ),
        }
    }

    /// Checks whether the memory behind a place can be written through.
    fn check_place_mutability(&self, place: &Expr) -> Result<(), PlaceMutabilityError> {
        match &place.kind {
            ExprKind::Var(name) => {
                if let Some(var) = self.lookup_local(name) {
                    if var.mutable {
                        Ok(())
                    } else {
                        Err(PlaceMutabilityError::ImmutableVariable(name.clone()))
                    }
                } else {
                    match self.items.get(name) {
                        Some(item) if item.kind == ItemKind::StaticMut => Ok(()),
                        Some(item) => Err(PlaceMutabilityError::ImmutableItem(
                            String::from(if item.kind == ItemKind::Const {
                                "constant"
                            } else {
                                "immutable static"
                            }),
                            name.clone(),
                        )),
                        None => Err(PlaceMutabilityError::NotPlace),
                    }
                }
            }
            ExprKind::Deref { expr } => match expr.ty {
                Ty::Ref { mutable: true, .. } => Ok(()),
                Ty::Ref { mutable: false, .. } => Err(PlaceMutabilityError::ImmutableReference),
                _ => Err(PlaceMutabilityError::NotPlace),
            },
            ExprKind::Field { base, .. } => match base.ty {
                Ty::Ref { mutable: true, .. } => Ok(()),
                Ty::Ref { mutable: false, .. } => Err(PlaceMutabilityError::ImmutableReference),
                _ => self.check_place_mutability(base),
            },
            ExprKind::Index { base, .. } => match base.ty {
                Ty::Slice { mutable: true, .. } => Ok(()),
                Ty::Slice { mutable: false, .. } => Err(PlaceMutabilityError::ImmutableSlice),
                _ => self.check_place_mutability(base),
            },
            _ => Err(PlaceMutabilityError::NotPlace),
        }
    }

    /// Type-checks one expression. `expected` drives literal inference (an
    /// integer literal takes the expected integer type, or `i64` when
    /// unconstrained) and is validated against the resulting type.
    fn check_expr(&mut self, expr: &mut Expr, expected: Option<Ty>) -> Result<Ty, Diagnostic> {
        let span = expr.span;
        let mut replacement: Option<ExprKind> = None;
        let mut ty = self.check_expr_kind(expr, expected, &mut replacement)?;
        if let Some(replacement) = replacement {
            expr.kind = replacement;
        }
        // Move tracking: reading a place that yields a non-`Copy` value in
        // value position moves it and reports already-moved places. Place-
        // context reads are handled by `check_place_expr`/`check_call_argument`,
        // and assignment targets are writes, not reads.
        if self.place_depth == 0
            && self.assign_target_depth == 0
            && self.ty_is_noncopy(ty)
            && let Some(key) = self.expr_place_key(expr)
        {
            self.check_place_moved(&key, span)?;
            self.moved_places.insert(key);
        }
        if let Some(expected) = expected {
            expr.ty = ty;
            if let Err(original) = self.expect_type(ty, expected, span) {
                // `&T` to `&dyn Trait` and `&array` to `&[T]` unsizing apply
                // at any expected-type position (`let`, `return`,
                // assignment, match arms), not only call arguments and
                // struct fields. On success the expression's type becomes
                // the coerced borrow type with the region preserved. When
                // the shapes match but the coercion itself fails (e.g. the
                // trait bound), its diagnostic is more specific than the
                // plain type mismatch.
                match self.coerce_checked_value(expr, expected) {
                    Ok(()) => ty = expr.ty,
                    Err(coercion) => {
                        let unsizing = matches!(expr.ty, Ty::Ref { .. })
                            && matches!(expected, Ty::Slice { .. } | Ty::Dyn { .. });
                        return Err(if unsizing { coercion } else { original });
                    }
                }
            }
        }
        expr.ty = ty;
        Ok(ty)
    }

    /// True when `type_expr` mentions a template type parameter that has not
    /// been bound in `substitutions` yet, or any of the template's lifetime
    /// parameters (which bind structurally at the call site, not through
    /// type resolution).
    fn type_expr_has_unbound(
        &self,
        type_expr: &TypeExpr,
        template_params: &[TypeParam],
        lifetime_params: &[String],
        substitutions: &BTreeMap<String, Ty>,
    ) -> bool {
        if type_expr_mentions_lifetime_params(type_expr, lifetime_params) {
            return true;
        }
        match &type_expr.kind {
            TypeExprKind::Named(name) => {
                template_params.iter().any(|param| &param.name == name)
                    && !substitutions.contains_key(name)
            }
            TypeExprKind::Generic { arguments, .. } => arguments.iter().any(|argument| {
                self.type_expr_has_unbound(
                    argument,
                    template_params,
                    lifetime_params,
                    substitutions,
                )
            }),
            TypeExprKind::Array { element, .. } | TypeExprKind::Slice { element, .. } => {
                self.type_expr_has_unbound(element, template_params, lifetime_params, substitutions)
            }
            TypeExprKind::Ref { inner, .. } => {
                self.type_expr_has_unbound(inner, template_params, lifetime_params, substitutions)
            }
            TypeExprKind::DynRef { .. } => false,
        }
    }

    /// Resolves `type_expr` if all template type parameters it mentions are
    /// already bound.
    fn expected_param_type(
        &mut self,
        module: &str,
        type_expr: &TypeExpr,
        template_params: &[TypeParam],
        lifetime_params: &[String],
        substitutions: &BTreeMap<String, Ty>,
    ) -> Result<Option<Ty>, Diagnostic> {
        if self.type_expr_has_unbound(type_expr, template_params, lifetime_params, substitutions) {
            return Ok(None);
        }
        let mut parameters = self.current_type_params.clone();
        for (name, ty) in substitutions {
            parameters.insert(name.clone(), *ty);
        }
        self.env.resolve(module, type_expr, &parameters).map(Some)
    }

    /// Matches a template type expression against a concrete actual type,
    /// binding template parameters in `substitutions`. Lifetime parameters
    /// are ignored here: they bind structurally against the resolved
    /// signature types at the call site.
    fn unify_type(
        &mut self,
        module: &str,
        template_params: &[TypeParam],
        lifetime_params: &[String],
        substitutions: &mut BTreeMap<String, Ty>,
        type_expr: &TypeExpr,
        actual: Ty,
    ) -> Result<(), Diagnostic> {
        if actual == Ty::Never {
            return Ok(());
        }
        match &type_expr.kind {
            TypeExprKind::Named(name) => {
                if template_params.iter().any(|param| &param.name == name) {
                    match substitutions.get(name) {
                        Some(existing) if *existing != actual => {
                            return Err(Diagnostic::new(
                                format!(
                                    "type mismatch for type parameter `{name}`: expected `{}`, found `{}`",
                                    self.env.type_name(*existing),
                                    self.env.type_name(actual)
                                ),
                                type_expr.span,
                            ));
                        }
                        Some(_) => return Ok(()),
                        None => {
                            substitutions.insert(name.clone(), actual);
                            return Ok(());
                        }
                    }
                }
                let mut parameters = self.current_type_params.clone();
                for (param, ty) in substitutions.iter() {
                    parameters.insert(param.clone(), *ty);
                }
                let expected = self.env.resolve(module, type_expr, &parameters)?;
                if expected == actual {
                    Ok(())
                } else {
                    Err(Diagnostic::new(
                        format!(
                            "expected `{}`, found `{}`",
                            self.env.type_name(expected),
                            self.env.type_name(actual)
                        ),
                        type_expr.span,
                    ))
                }
            }
            TypeExprKind::Generic {
                path, arguments, ..
            } => {
                if !self.type_expr_has_unbound(
                    type_expr,
                    template_params,
                    lifetime_params,
                    substitutions,
                ) {
                    let mut parameters = self.current_type_params.clone();
                    for (param, ty) in substitutions.iter() {
                        parameters.insert(param.clone(), *ty);
                    }
                    let expected = self.env.resolve(module, type_expr, &parameters)?;
                    if expected == actual {
                        return Ok(());
                    }
                    return Err(Diagnostic::new(
                        format!(
                            "expected `{}`, found `{}`",
                            self.env.type_name(expected),
                            self.env.type_name(actual)
                        ),
                        type_expr.span,
                    ));
                }
                let Some(TypeName::Generic(template)) =
                    self.env
                        .names
                        .resolve_type_path(module, path, type_expr.span)?
                else {
                    return Err(Diagnostic::new(
                        format!("unknown generic type `{path}`"),
                        type_expr.span,
                    ));
                };
                let (template_arguments, concrete_template) = match actual {
                    Ty::Struct { index, .. } => {
                        self.env.ensure_struct(index as usize, type_expr.span)?;
                        let entry = &self.env.structs[index as usize];
                        (entry.type_arguments.clone(), entry.template.clone())
                    }
                    Ty::Enum { index, .. } => {
                        self.env.ensure_enum(index as usize, type_expr.span)?;
                        let entry = &self.env.enums[index as usize];
                        (entry.type_arguments.clone(), entry.template.clone())
                    }
                    _ => {
                        return Err(Diagnostic::new(
                            format!(
                                "expected an instance of `{template}`, found `{}`",
                                self.env.type_name(actual)
                            ),
                            type_expr.span,
                        ));
                    }
                };
                if concrete_template.as_deref() != Some(template.as_str()) {
                    return Err(Diagnostic::new(
                        format!(
                            "expected an instance of `{template}`, found `{}`",
                            self.env.type_name(actual)
                        ),
                        type_expr.span,
                    ));
                }
                if template_arguments.len() != arguments.len() {
                    return Err(Diagnostic::new(
                        format!(
                            "generic type `{template}` expects {} type argument(s) but {} were supplied",
                            template_arguments.len(),
                            arguments.len()
                        ),
                        type_expr.span,
                    ));
                }
                for (argument, concrete) in arguments.iter().zip(&template_arguments) {
                    self.unify_type(
                        module,
                        template_params,
                        lifetime_params,
                        substitutions,
                        argument,
                        *concrete,
                    )?;
                }
                Ok(())
            }
            TypeExprKind::Array { element, length } => {
                let Ty::Array {
                    element: actual_element,
                    length: actual_length,
                    ..
                } = actual
                else {
                    return Err(Diagnostic::new(
                        format!("expected an array, found `{}`", self.env.type_name(actual)),
                        type_expr.span,
                    ));
                };
                if *length != u64::from(actual_length) {
                    return Err(Diagnostic::new(
                        format!(
                            "expected an array of length {length}, found `{}`",
                            self.env.type_name(actual)
                        ),
                        type_expr.span,
                    ));
                }
                let element_ty = self.env.type_table[actual_element as usize];
                self.unify_type(
                    module,
                    template_params,
                    lifetime_params,
                    substitutions,
                    element,
                    element_ty,
                )
            }
            TypeExprKind::Ref { mutable, inner, .. } => {
                let Ty::Ref {
                    inner: actual_inner,
                    mutable: actual_mutable,
                    ..
                } = actual
                else {
                    return Err(Diagnostic::new(
                        format!(
                            "expected a reference, found `{}`",
                            self.env.type_name(actual)
                        ),
                        type_expr.span,
                    ));
                };
                if *mutable != actual_mutable {
                    return Err(Diagnostic::new(
                        format!(
                            "expected a reference with matching mutability, found `{}`",
                            self.env.type_name(actual)
                        ),
                        type_expr.span,
                    ));
                }
                let inner_ty = self.env.type_table[actual_inner as usize];
                self.unify_type(
                    module,
                    template_params,
                    lifetime_params,
                    substitutions,
                    inner,
                    inner_ty,
                )
            }
            TypeExprKind::Slice {
                mutable, element, ..
            } => {
                // A slice parameter accepts either an actual slice or `&array`,
                // which the checker coerces to a slice once the element type is
                // known.
                let (actual_mutable, actual_element_ty) = match actual {
                    Ty::Slice {
                        element: actual_element,
                        mutable: actual_mutable,
                        ..
                    } => (actual_mutable, self.env.type_table[actual_element as usize]),
                    Ty::Ref {
                        inner: actual_inner,
                        mutable: actual_mutable,
                        ..
                    } => {
                        let inner_ty = self.env.type_table[actual_inner as usize];
                        match inner_ty {
                            Ty::Array {
                                element: actual_element,
                                ..
                            } => (actual_mutable, self.env.type_table[actual_element as usize]),
                            _ => {
                                return Err(Diagnostic::new(
                                    format!(
                                        "expected a slice, found `{}`",
                                        self.env.type_name(actual)
                                    ),
                                    type_expr.span,
                                ));
                            }
                        }
                    }
                    _ => {
                        return Err(Diagnostic::new(
                            format!("expected a slice, found `{}`", self.env.type_name(actual)),
                            type_expr.span,
                        ));
                    }
                };
                if *mutable != actual_mutable {
                    return Err(Diagnostic::new(
                        format!(
                            "expected a slice with matching mutability, found `{}`",
                            self.env.type_name(actual)
                        ),
                        type_expr.span,
                    ));
                }
                self.unify_type(
                    module,
                    template_params,
                    lifetime_params,
                    substitutions,
                    element,
                    actual_element_ty,
                )
            }
            TypeExprKind::DynRef {
                mutable,
                path,
                lifetime,
            } => {
                // Lifetime parameters bind at the call site; compare the
                // trait and mutability only.
                let Some(trait_key) =
                    self.env
                        .names
                        .resolve_trait_path(module, path, type_expr.span)?
                else {
                    return Err(Diagnostic::new(
                        format!("unknown trait `{path}`"),
                        type_expr.span,
                    ));
                };
                let _ = lifetime;
                match actual {
                    Ty::Dyn {
                        trait_index,
                        mutable: actual_mutable,
                        ..
                    } if self.env.trait_keys[trait_index as usize] == trait_key
                        && *mutable == actual_mutable =>
                    {
                        Ok(())
                    }
                    // `&T`/`&mut T` coerce to `&dyn Trait`/`&mut dyn Trait`
                    // at the coercion site; when the expected type was
                    // deferred (lifetime parameters), the argument is still
                    // a plain reference here.
                    Ty::Ref { .. } => Ok(()),
                    _ => Err(Diagnostic::new(
                        format!(
                            "expected a trait object, found `{}`",
                            self.env.type_name(actual)
                        ),
                        type_expr.span,
                    )),
                }
            }
        }
    }

    /// Type-checks one argument against a template parameter type, updating
    /// type-parameter substitutions.
    fn infer_one_argument(
        &mut self,
        module: &str,
        template_params: &[TypeParam],
        lifetime_params: &[String],
        substitutions: &mut BTreeMap<String, Ty>,
        parameter_type: &TypeExpr,
        argument: &mut Expr,
    ) -> Result<Ty, Diagnostic> {
        let expected = self.expected_param_type(
            module,
            parameter_type,
            template_params,
            lifetime_params,
            substitutions,
        )?;
        let actual = self.check_call_argument(
            argument,
            expected,
            expected.is_some_and(is_mut_borrow_ty) || type_expr_mut_borrow_top(parameter_type),
            argument.span,
        )?;
        self.unify_type(
            module,
            template_params,
            lifetime_params,
            substitutions,
            parameter_type,
            actual,
        )?;
        Ok(actual)
    }

    /// Type-checks every argument once, non-integer-literal arguments first so
    /// they drive type-parameter inference before literals are defaulted.
    fn infer_argument_types(
        &mut self,
        module: &str,
        template_params: &[TypeParam],
        lifetime_params: &[String],
        substitutions: &mut BTreeMap<String, Ty>,
        parameter_types: &[TypeExpr],
        arguments: &mut [Expr],
    ) -> Result<Vec<Ty>, Diagnostic> {
        let mut argument_types: Vec<Ty> = alloc::vec![Ty::Unit; arguments.len()];
        for pass in 0..2 {
            for index in 0..arguments.len() {
                let literal = is_literal_expr(&arguments[index]);
                if (pass == 0 && literal) || (pass == 1 && !literal) {
                    continue;
                }
                argument_types[index] = self.infer_one_argument(
                    module,
                    template_params,
                    lifetime_params,
                    substitutions,
                    &parameter_types[index],
                    &mut arguments[index],
                )?;
            }
        }
        Ok(argument_types)
    }

    /// Verifies an already-checked value expression against a concrete type,
    /// applying the `&array` to `&[T]` slice coercion when it applies.
    fn coerce_checked_value(&mut self, expr: &mut Expr, expected: Ty) -> Result<(), Diagnostic> {
        if expr.ty == expected || expr.ty == Ty::Never {
            return Ok(());
        }
        if let Some((actual_region, expected_region, mutable)) =
            same_borrow_shape(expr.ty, expected)
            && self.region_compatible(actual_region, expected_region, mutable)
        {
            return Ok(());
        }
        // Aggregate instances of the same template whose region arguments
        // differ only covariantly are compatible too.
        if self.tys_compatible_modulo_regions(expr.ty, expected, true) {
            return Ok(());
        }
        if let (
            Ty::Slice {
                element, mutable, ..
            },
            Ty::Ref {
                inner,
                mutable: reference_mutable,
                ..
            },
        ) = (expected, expr.ty)
            && reference_mutable == mutable
        {
            let inner_ty = self.env.type_table[inner as usize];
            if let Ty::Array {
                element: array_element,
                ..
            } = inner_ty
                && array_element == element
            {
                // Preserve the borrow's region across the `&array` to
                // `&[T]` coercion, but only when it satisfies the expected
                // region.
                let region = top_region(expr.ty).unwrap_or(Region::Infer);
                let expected_region = top_region(expected).unwrap_or(Region::Infer);
                if self.region_compatible(region, expected_region, mutable) {
                    expr.ty = set_top_region(expected, region);
                    return Ok(());
                }
            }
        }
        // `&T` to `&dyn Trait` unsizing on an already-checked reference
        // value (call arguments, struct fields). The fat pointer keeps the
        // reference's region.
        if let (
            Ty::Dyn {
                trait_index,
                mutable: dyn_mutable,
                ..
            },
            Ty::Ref {
                inner,
                mutable: reference_mutable,
                region,
                ..
            },
        ) = (expected, expr.ty)
            && reference_mutable == dyn_mutable
        {
            let inner_ty = self.env.type_table[inner as usize];
            let trait_key = self.env.trait_keys[trait_index as usize].clone();
            if !self.type_implements_trait(&trait_key, inner_ty, expr.span, 0)? {
                return Err(Diagnostic::new(
                    format!(
                        "type `{}` does not implement trait `{trait_key}`",
                        self.env.type_name(inner_ty)
                    ),
                    expr.span,
                ));
            }
            // The unsized fat pointer keeps the reference's region; it must
            // satisfy the expected region.
            let expected_region = top_region(expected).unwrap_or(Region::Infer);
            if !self.region_compatible(region, expected_region, dyn_mutable) {
                return Err(Diagnostic::new(
                    format!(
                        "expected `{}`, found `{}`",
                        self.env.type_name(expected),
                        self.env.type_name(expr.ty)
                    ),
                    expr.span,
                ));
            }
            let methods = self.resolve_vtable_methods(&trait_key, inner_ty, expr.span)?;
            self.dyn_vtables.insert((trait_index, inner_ty), methods);
            expr.ty = Ty::Dyn {
                trait_index,
                mutable: dyn_mutable,
                region,
            };
            return Ok(());
        }
        Err(Diagnostic::new(
            format!(
                "expected `{}`, found `{}`",
                self.env.type_name(expected),
                self.env.type_name(expr.ty)
            ),
            expr.span,
        ))
    }

    /// Creates (or reuses) the concrete instance of a generic function for
    /// `type_arguments`, registers its signature, and queues its body for
    /// checking.
    fn instantiate_function(
        &mut self,
        template_key: &str,
        type_arguments: &[Ty],
        span: Span,
    ) -> Result<(String, FnSig), Diagnostic> {
        let template = self.env.templates.functions[template_key].clone();
        if type_arguments.len() != template.type_params.len() {
            return Err(Diagnostic::new(
                format!(
                    "generic function `{template_key}` expects {} type argument(s) but {} were supplied",
                    template.type_params.len(),
                    type_arguments.len()
                ),
                span,
            ));
        }
        let concrete_name = format!(
            "{}<{}>",
            template.name,
            self.env.type_arguments_name(type_arguments)
        );
        let concrete_key = qualified_name(&template.module, &concrete_name);
        if let Some(signature) = self.signatures.get(&concrete_key) {
            return Ok((concrete_key, signature.clone()));
        }
        if self.signatures.len() >= 256 {
            return Err(Diagnostic::new(
                "generic instantiation limit exceeded",
                span,
            ));
        }
        let substitutions: BTreeMap<String, Ty> = template
            .type_params
            .iter()
            .map(|param| param.name.clone())
            .zip(type_arguments.iter().copied())
            .collect();
        for (param, argument) in template.type_params.iter().zip(type_arguments.iter()) {
            for bound in &param.bounds {
                let Some(trait_key) =
                    self.env
                        .names
                        .resolve_trait_path(&template.module, &bound.path, bound.span)?
                else {
                    return Err(Diagnostic::new(
                        format!("unknown trait `{}`", bound.path),
                        bound.span,
                    ));
                };
                if !self.type_implements_trait(&trait_key, *argument, span, 0)? {
                    return Err(Diagnostic::new(
                        format!(
                            "type `{}` does not implement trait `{trait_key}`",
                            self.env.type_name(*argument)
                        ),
                        span,
                    ));
                }
            }
        }
        let lifetimes = self
            .env
            .begin_signature_lifetimes(&template.lifetime_params);
        let mut params = Vec::with_capacity(template.params.len());
        for param in &template.params {
            let ty = self
                .env
                .resolve(&template.module, &param.ty, &substitutions)?;
            if ty == Ty::Never {
                return Err(Diagnostic::new(
                    "the never type `!` cannot be used as a parameter type",
                    param.ty.span,
                ));
            }
            params.push(ty);
        }
        let mut ret = match &template.ret {
            Some(ty) => self.env.resolve(&template.module, ty, &substitutions)?,
            None => Ty::Unit,
        };
        self.env
            .elide_lifetimes(&mut params, &mut ret, false, template.name_span)?;
        self.env
            .finish_signature_lifetimes(&lifetimes, template.name_span)?;
        let signature = FnSig {
            params,
            ret,
            lifetimes,
        };
        if signature.argument_words() > MAX_ARGUMENT_WORDS {
            return Err(Diagnostic::new(
                format!(
                    "`{}` takes {} argument words; rustz supports at most {MAX_ARGUMENT_WORDS} (passed in registers)",
                    template.name,
                    signature.argument_words(),
                ),
                template.name_span,
            ));
        }
        self.signatures
            .insert(concrete_key.clone(), signature.clone());
        let mut function = template;
        function.name = concrete_name;
        function.type_params.clear();
        self.pending_functions.push_back(PendingFunction {
            function,
            type_params: substitutions,
        });
        Ok((concrete_key, signature))
    }

    /// Type-checks a call to a generic function, inferring type arguments from
    /// the arguments (and, for parameters not inferred from arguments, the
    /// expected result type), then rewrites the callee to the concrete key.
    fn instantiate_generic_function_call(
        &mut self,
        template_key: &str,
        callee: &mut String,
        args: &mut [Expr],
        expected: Option<Ty>,
        span: Span,
    ) -> Result<Ty, Diagnostic> {
        let template = self.env.templates.functions[template_key].clone();
        if args.len() != template.params.len() {
            return Err(Diagnostic::new(
                format!(
                    "`{callee}` takes {} argument(s) but {} were supplied",
                    template.params.len(),
                    args.len()
                ),
                span,
            ));
        }
        let parameter_types: Vec<TypeExpr> = template
            .params
            .iter()
            .map(|param| param.ty.clone())
            .collect();
        let mut substitutions: BTreeMap<String, Ty> = BTreeMap::new();
        // 1. Non-integer-literal arguments fix concrete type parameters first.
        for (index, argument) in args.iter_mut().enumerate() {
            if is_literal_expr(argument) {
                continue;
            }
            self.infer_one_argument(
                &template.module,
                &template.type_params,
                &template.lifetime_params,
                &mut substitutions,
                &parameter_types[index],
                argument,
            )?;
        }
        // 2. The expected result type binds any type parameters not determined
        // by the arguments (e.g. `fn make<T>() -> T` or `let x: u8 = identity(1);`).
        if let Some(expected_ty) = expected
            && expected_ty != Ty::Never
            && let Some(ret_expr) = &template.ret
            && self.type_expr_has_unbound(
                ret_expr,
                &template.type_params,
                &template.lifetime_params,
                &substitutions,
            )
        {
            self.unify_type(
                &template.module,
                &template.type_params,
                &template.lifetime_params,
                &mut substitutions,
                ret_expr,
                expected_ty,
            )?;
        }
        // 3. Integer literals now adapt to any parameters bound above.
        for (index, argument) in args.iter_mut().enumerate() {
            if !is_literal_expr(argument) {
                continue;
            }
            self.infer_one_argument(
                &template.module,
                &template.type_params,
                &template.lifetime_params,
                &mut substitutions,
                &parameter_types[index],
                argument,
            )?;
        }
        for param in &template.type_params {
            if !substitutions.contains_key(&param.name) {
                return Err(Diagnostic::new(
                    format!(
                        "cannot infer type parameter `{}` for call to `{callee}`; add a type annotation or a typed argument",
                        param.name
                    ),
                    span,
                ));
            }
        }
        // Borrow regions inside inferred type arguments (`identity(&x)`
        // instantiates `T` at `&i64`) are call-site facts, not signature
        // facts: normalize them to fresh named regions so the instance body
        // checks consistently; each call binds them to the argument's real
        // region.
        let mut type_arguments = Vec::with_capacity(template.type_params.len());
        for param in &template.type_params {
            let mut argument = substitutions[&param.name];
            if let Some(region) = top_region_mut(&mut argument)
                && matches!(region, Region::Local | Region::Temp | Region::Infer)
            {
                let id = self.env.fresh_region("_");
                *region = Region::Named(id);
            }
            type_arguments.push(argument);
        }
        let (concrete_key, signature) =
            self.instantiate_function(template_key, &type_arguments, span)?;
        // Bind the callee's lifetime regions structurally — including
        // regions nested inside aggregate type arguments — then substitute
        // them into the parameter and return types.
        let mut bindings: BTreeMap<u32, Region> = BTreeMap::new();
        for (argument, parameter_ty) in args.iter().zip(&signature.params) {
            self.bind_regions_deep(*parameter_ty, argument.ty, &mut bindings, span)?;
        }
        let mut concrete_params = Vec::with_capacity(signature.params.len());
        for parameter_ty in &signature.params {
            concrete_params.push(self.substitute_regions_deep(*parameter_ty, &bindings, span)?);
        }
        for (argument, parameter_ty) in args.iter_mut().zip(&concrete_params) {
            self.coerce_checked_value(argument, *parameter_ty)?;
        }
        *callee = concrete_key;
        self.substitute_regions_deep(signature.ret, &bindings, span)
    }

    /// Resolves `Enum::Variant` when `Enum` names a generic enum template.
    fn resolve_generic_enum_variant(
        &self,
        path: &str,
        span: Span,
    ) -> Result<Option<(String, String)>, Diagnostic> {
        let Some((prefix, variant)) = path.rsplit_once("::") else {
            return Ok(None);
        };
        match self
            .env
            .names
            .resolve_type_path(&self.current_module, prefix, span)?
        {
            Some(TypeName::Generic(template)) => {
                match self.env.names.generic_types.get(&template) {
                    Some((GenericTypeKind::Enum, _)) => {
                        let definition = &self.env.templates.enums[&template];
                        if definition
                            .variants
                            .iter()
                            .any(|candidate| candidate.name == variant)
                        {
                            Ok(Some((template, String::from(variant))))
                        } else {
                            Err(Diagnostic::new(
                                format!("enum `{template}` has no variant `{variant}`"),
                                span,
                            ))
                        }
                    }
                    _ => Ok(None),
                }
            }
            _ => Ok(None),
        }
    }

    /// Infers the type arguments of a generic enum constructor, instantiates
    /// the concrete enum, and validates the payload expressions.
    fn instantiate_generic_enum_variant(
        &mut self,
        template_key: &str,
        variant: &str,
        args: &mut [Expr],
        expected: Option<Ty>,
        span: Span,
    ) -> Result<(Ty, EnumLayout), Diagnostic> {
        let template = self.env.templates.enums[template_key].clone();
        let variant_def = template
            .variants
            .iter()
            .find(|candidate| candidate.name == variant)
            .expect("caller validated the variant")
            .clone();
        if args.len() != variant_def.fields.len() {
            return Err(Diagnostic::new(
                format!(
                    "variant `{template_key}::{variant}` takes {} value(s) but {} were supplied",
                    variant_def.fields.len(),
                    args.len()
                ),
                span,
            ));
        }
        let mut substitutions: BTreeMap<String, Ty> = BTreeMap::new();
        if let Some(Ty::Enum { index, .. }) = expected {
            self.env.ensure_enum(index as usize, span)?;
            let entry = &self.env.enums[index as usize];
            if entry.template.as_deref() == Some(template_key)
                && entry.type_arguments.len() == template.type_params.len()
            {
                for (param, argument) in template.type_params.iter().zip(&entry.type_arguments) {
                    substitutions.insert(param.name.clone(), *argument);
                }
            }
        }
        let argument_types = self.infer_argument_types(
            &template.module,
            &template.type_params,
            &template.lifetime_params,
            &mut substitutions,
            &variant_def.fields,
            args,
        )?;
        for param in &template.type_params {
            if !substitutions.contains_key(&param.name) {
                return Err(Diagnostic::new(
                    format!(
                        "cannot infer type parameter `{}` for `{template_key}::{variant}`; add a type annotation or a typed argument",
                        param.name
                    ),
                    span,
                ));
            }
        }
        let type_arguments: Vec<Ty> = template
            .type_params
            .iter()
            .map(|param| substitutions[&param.name])
            .collect();
        let field_exprs: Vec<(&TypeExpr, Ty, Span)> = variant_def
            .fields
            .iter()
            .zip(&argument_types)
            .map(|(field, ty)| (field, *ty, field.span))
            .collect();
        let regions = self.infer_aggregate_regions(
            false,
            template_key,
            &template.lifetime_params,
            &field_exprs,
            expected,
            span,
        )?;
        let concrete_ty =
            self.env
                .instantiate_type(template_key, &type_arguments, &regions, span)?;
        let Ty::Enum { index, .. } = concrete_ty else {
            unreachable!("enum template instantiates to an enum")
        };
        let layout = self.env.enum_layout(index).clone();
        let variant_layout = layout
            .variants
            .iter()
            .find(|candidate| candidate.name == variant)
            .expect("variant exists in the concrete layout")
            .clone();
        for (argument, field_ty) in args.iter_mut().zip(&variant_layout.fields) {
            self.coerce_checked_value(argument, *field_ty)?;
        }
        Ok((concrete_ty, layout))
    }

    /// Infers the type arguments of a generic struct literal from the expected
    /// type and/or field initializers, instantiates the concrete struct, and
    /// validates the initializers.
    fn infer_generic_struct_literal(
        &mut self,
        template_key: &str,
        fields: &mut [FieldInit],
        expected: Option<Ty>,
        span: Span,
    ) -> Result<Ty, Diagnostic> {
        let template = self.env.templates.structs[template_key].clone();
        let mut substitutions: BTreeMap<String, Ty> = BTreeMap::new();
        if let Some(Ty::Struct { index, .. }) = expected {
            self.env.ensure_struct(index as usize, span)?;
            let entry = &self.env.structs[index as usize];
            if entry.template.as_deref() == Some(template_key)
                && entry.type_arguments.len() == template.type_params.len()
            {
                for (param, argument) in template.type_params.iter().zip(&entry.type_arguments) {
                    substitutions.insert(param.name.clone(), *argument);
                }
            }
        }
        let mut seen: BTreeMap<String, ()> = BTreeMap::new();
        for init in fields.iter() {
            if seen.insert(init.name.clone(), ()).is_some() {
                return Err(Diagnostic::new(
                    format!(
                        "field `{}` specified more than once in `{template_key}` initializer",
                        init.name
                    ),
                    init.name_span,
                ));
            }
            if !template.fields.iter().any(|field| field.name == init.name) {
                return Err(Diagnostic::new(
                    format!("struct `{template_key}` has no field `{}`", init.name),
                    init.name_span,
                ));
            }
        }
        for field in &template.fields {
            if !seen.contains_key(&field.name) {
                return Err(Diagnostic::new(
                    format!(
                        "missing field `{}` in initializer of `{template_key}`",
                        field.name
                    ),
                    span,
                ));
            }
        }
        for pass in 0..2 {
            for init in fields.iter_mut() {
                let literal = is_literal_expr(&init.value);
                if (pass == 0 && literal) || (pass == 1 && !literal) {
                    continue;
                }
                let field = template
                    .fields
                    .iter()
                    .find(|field| field.name == init.name)
                    .expect("field name was validated");
                let expected_ty = self.expected_param_type(
                    &template.module,
                    &field.ty,
                    &template.type_params,
                    &template.lifetime_params,
                    &substitutions,
                )?;
                let actual = self.check_expr(&mut init.value, expected_ty)?;
                self.unify_type(
                    &template.module,
                    &template.type_params,
                    &template.lifetime_params,
                    &mut substitutions,
                    &field.ty,
                    actual,
                )?;
            }
        }
        for param in &template.type_params {
            if !substitutions.contains_key(&param.name) {
                return Err(Diagnostic::new(
                    format!(
                        "cannot infer type parameter `{}` for struct `{template_key}`; add a type annotation",
                        param.name
                    ),
                    span,
                ));
            }
        }
        let type_arguments: Vec<Ty> = template
            .type_params
            .iter()
            .map(|param| substitutions[&param.name])
            .collect();
        let mut field_exprs: Vec<(&TypeExpr, Ty, Span)> = Vec::with_capacity(fields.len());
        for init in fields.iter() {
            let field = template
                .fields
                .iter()
                .find(|field| field.name == init.name)
                .expect("field name was validated");
            field_exprs.push((&field.ty, init.value.ty, field.ty.span));
        }
        let regions = self.infer_aggregate_regions(
            true,
            template_key,
            &template.lifetime_params,
            &field_exprs,
            expected,
            span,
        )?;
        let concrete_ty =
            self.env
                .instantiate_type(template_key, &type_arguments, &regions, span)?;
        let Ty::Struct { index, .. } = concrete_ty else {
            unreachable!("struct template instantiates to a struct")
        };
        let structure = self.env.struct_layout(index).clone();
        for init in fields.iter_mut() {
            let field = structure
                .field(&init.name)
                .expect("field exists in the concrete layout");
            if !self.field_is_visible(&structure, field) {
                return Err(Diagnostic::new(
                    format!(
                        "field `{}` of struct `{}` is private",
                        init.name, structure.name
                    ),
                    init.name_span,
                ));
            }
            self.coerce_checked_value(&mut init.value, field.ty)?;
        }
        Ok(concrete_ty)
    }

    fn check_expr_kind(
        &mut self,
        expr: &mut Expr,
        expected: Option<Ty>,
        replacement: &mut Option<ExprKind>,
    ) -> Result<Ty, Diagnostic> {
        let span = expr.span;
        let expected_int = expected.filter(|ty| ty.is_int());
        match &mut expr.kind {
            ExprKind::Int(value) => {
                let ty = expected_int.unwrap_or(Ty::I64);
                let Ty::Int(int) = ty else {
                    unreachable!("expected_int is an integer type")
                };
                if !int.fits_literal(*value, false) {
                    return Err(Diagnostic::new(
                        format!("integer literal `{value}` does not fit `{}`", int.name()),
                        span,
                    ));
                }
                Ok(ty)
            }
            ExprKind::Bool(_) => Ok(Ty::Bool),
            ExprKind::Str(_) => Ok(Ty::Str),
            ExprKind::Var(name) => {
                if let Some(var) = self.lookup_local(name) {
                    let var_ty = var.ty;
                    let root = LoanRoot::Local(var.id);
                    self.check_borrow_use(&root, name, false, span)?;
                    return Ok(var_ty);
                }
                match self
                    .env
                    .names
                    .resolve_value_path(&self.current_module, name, span)?
                {
                    Some(ValueTarget::Item(canonical)) => {
                        let Some(item) = self.items.get(&canonical) else {
                            return Err(Diagnostic::new(
                                format!("`{name}` is used before it is defined"),
                                span,
                            ));
                        };
                        let ty = item.ty;
                        *name = canonical;
                        let root = LoanRoot::Item(name.clone());
                        self.check_borrow_use(&root, name, false, span)?;
                        Ok(ty)
                    }
                    Some(ValueTarget::Function(canonical)) => Err(Diagnostic::new(
                        format!("function `{canonical}` cannot be used as a value"),
                        span,
                    )),
                    Some(ValueTarget::GenericFunction(canonical)) => Err(Diagnostic::new(
                        format!("function `{canonical}` cannot be used as a value"),
                        span,
                    )),
                    Some(ValueTarget::Variant {
                        enum_index,
                        variant,
                    }) => {
                        let layout = self.env.enum_layout(enum_index).clone();
                        let Some(variant_layout) =
                            layout.variants.iter().find(|v| v.name == variant)
                        else {
                            unreachable!("NameTables validated the variant")
                        };
                        if !variant_layout.fields.is_empty() {
                            return Err(Diagnostic::new(
                                format!(
                                    "variant `{}::{variant}` takes {} value(s) but 0 were supplied",
                                    layout.name,
                                    variant_layout.fields.len()
                                ),
                                span,
                            ));
                        }
                        *replacement = Some(ExprKind::EnumValue {
                            enum_name: layout.name.clone(),
                            enum_span: span,
                            variant,
                            variant_span: span,
                            args: Vec::new(),
                        });
                        Ok(Ty::Enum {
                            index: enum_index,
                            words: layout.total_words(),
                        })
                    }
                    None => {
                        if let Some((template, variant)) =
                            self.resolve_generic_enum_variant(name, span)?
                        {
                            let mut no_args: Vec<Expr> = Vec::new();
                            let (concrete_ty, layout) = self.instantiate_generic_enum_variant(
                                &template,
                                &variant,
                                &mut no_args,
                                expected,
                                span,
                            )?;
                            *replacement = Some(ExprKind::EnumValue {
                                enum_name: layout.name.clone(),
                                enum_span: span,
                                variant,
                                variant_span: span,
                                args: Vec::new(),
                            });
                            return Ok(concrete_ty);
                        }
                        if let Some((prefix, member)) = name.rsplit_once("::")
                            && let Some(target) = self.resolve_type_prefix(prefix, span)?
                            && let Ty::Enum { index, .. } = target
                        {
                            let layout = self.env.enum_layout(index).clone();
                            if let Some(variant_index) = layout.variant_index(member) {
                                let variant_layout = &layout.variants[variant_index];
                                if !variant_layout.fields.is_empty() {
                                    return Err(Diagnostic::new(
                                        format!(
                                            "variant `{}::{member}` takes {} value(s) but 0 were supplied",
                                            layout.name,
                                            variant_layout.fields.len()
                                        ),
                                        span,
                                    ));
                                }
                                *replacement = Some(ExprKind::EnumValue {
                                    enum_name: layout.name.clone(),
                                    enum_span: span,
                                    variant: String::from(member),
                                    variant_span: span,
                                    args: Vec::new(),
                                });
                                return Ok(Ty::Enum {
                                    index,
                                    words: layout.total_words(),
                                });
                            }
                        }
                        if name.contains("::") {
                            Err(Diagnostic::new(format!("unresolved path `{name}`"), span))
                        } else {
                            Err(Diagnostic::new(format!("unknown variable `{name}`"), span))
                        }
                    }
                }
            }
            ExprKind::Call { callee, args } => {
                if callee == "__format" {
                    return self.check_format_call(args, span);
                }
                if let Some(signature) = builtin_signature(callee) {
                    if args.len() != signature.params.len() {
                        return Err(Diagnostic::new(
                            format!(
                                "`{callee}` takes {} argument(s) but {} were supplied",
                                signature.params.len(),
                                args.len()
                            ),
                            span,
                        ));
                    }
                    for (argument, expected_argument) in args.iter_mut().zip(&signature.params) {
                        self.check_expr(argument, Some(*expected_argument))?;
                    }
                    return Ok(signature.ret);
                }
                match self
                    .env
                    .names
                    .resolve_value_path(&self.current_module, callee, span)?
                {
                    Some(ValueTarget::Function(canonical)) => {
                        let signature = self
                            .signatures
                            .get(&canonical)
                            .cloned()
                            .expect("NameTables validated the function");
                        if args.len() != signature.params.len() {
                            return Err(Diagnostic::new(
                                format!(
                                    "`{callee}` takes {} argument(s) but {} were supplied",
                                    signature.params.len(),
                                    args.len()
                                ),
                                span,
                            ));
                        }
                        // Bind the callee's lifetime parameters to the
                        // regions of the corresponding arguments; named
                        // parameter regions are erased for the per-argument
                        // check and enforced here instead. Parameters whose
                        // regions appear inside aggregate arguments are
                        // checked without an expected type and verified
                        // after binding.
                        let mut bindings: BTreeMap<u32, Region> = BTreeMap::new();
                        let mut argument_tys = Vec::with_capacity(args.len());
                        for (argument, parameter_ty) in args.iter_mut().zip(&signature.params) {
                            let deferred = self.ty_has_nested_named_region(*parameter_ty);
                            let argument_ty = self.check_call_argument(
                                argument,
                                if deferred {
                                    None
                                } else {
                                    Some(erase_top_region(*parameter_ty))
                                },
                                is_mut_borrow_ty(*parameter_ty),
                                span,
                            )?;
                            argument_tys.push(argument_ty);
                        }
                        for (parameter_ty, argument_ty) in
                            signature.params.iter().zip(&argument_tys)
                        {
                            self.bind_regions_deep(
                                *parameter_ty,
                                *argument_ty,
                                &mut bindings,
                                span,
                            )?;
                        }
                        for (argument, parameter_ty) in args.iter_mut().zip(&signature.params) {
                            if self.ty_has_nested_named_region(*parameter_ty) {
                                let concrete =
                                    self.substitute_regions_deep(*parameter_ty, &bindings, span)?;
                                self.coerce_checked_value(argument, concrete)?;
                            }
                        }
                        *callee = canonical;
                        self.substitute_regions_deep(signature.ret, &bindings, span)
                    }
                    Some(ValueTarget::GenericFunction(template)) => self
                        .instantiate_generic_function_call(&template, callee, args, expected, span),
                    Some(ValueTarget::Variant {
                        enum_index,
                        variant,
                    }) => {
                        let layout = self.env.enum_layout(enum_index).clone();
                        let Some(variant_layout) =
                            layout.variants.iter().find(|v| v.name == variant)
                        else {
                            unreachable!("NameTables validated the variant")
                        };
                        if args.len() != variant_layout.fields.len() {
                            return Err(Diagnostic::new(
                                format!(
                                    "variant `{}::{variant}` takes {} value(s) but {} were supplied",
                                    layout.name,
                                    variant_layout.fields.len(),
                                    args.len()
                                ),
                                span,
                            ));
                        }
                        for (argument, field_ty) in args.iter_mut().zip(&variant_layout.fields) {
                            self.check_expr(argument, Some(*field_ty))?;
                        }
                        let taken_args = core::mem::take(args);
                        *replacement = Some(ExprKind::EnumValue {
                            enum_name: layout.name.clone(),
                            enum_span: span,
                            variant,
                            variant_span: span,
                            args: taken_args,
                        });
                        Ok(Ty::Enum {
                            index: enum_index,
                            words: layout.total_words(),
                        })
                    }
                    Some(ValueTarget::Item(canonical)) => Err(Diagnostic::new(
                        format!("`{canonical}` is not a function"),
                        span,
                    )),
                    None => {
                        if let Some((template, variant)) =
                            self.resolve_generic_enum_variant(callee, span)?
                        {
                            let (concrete_ty, layout) = self.instantiate_generic_enum_variant(
                                &template, &variant, args, expected, span,
                            )?;
                            let taken_args = core::mem::take(args);
                            *replacement = Some(ExprKind::EnumValue {
                                enum_name: layout.name.clone(),
                                enum_span: span,
                                variant,
                                variant_span: span,
                                args: taken_args,
                            });
                            return Ok(concrete_ty);
                        }
                        if let Some((prefix, member)) = callee.rsplit_once("::")
                            && let Some(target) = self.resolve_type_prefix(prefix, span)?
                        {
                            if let Ty::Enum { index, .. } = target {
                                let layout = self.env.enum_layout(index).clone();
                                if let Some(variant_index) = layout.variant_index(member) {
                                    let variant_layout = &layout.variants[variant_index];
                                    if args.len() != variant_layout.fields.len() {
                                        return Err(Diagnostic::new(
                                            format!(
                                                "variant `{}::{member}` takes {} value(s) but {} were supplied",
                                                layout.name,
                                                variant_layout.fields.len(),
                                                args.len()
                                            ),
                                            span,
                                        ));
                                    }
                                    for (argument, field_ty) in
                                        args.iter_mut().zip(&variant_layout.fields)
                                    {
                                        self.check_expr(argument, Some(*field_ty))?;
                                    }
                                    let taken_args = core::mem::take(args);
                                    *replacement = Some(ExprKind::EnumValue {
                                        enum_name: layout.name.clone(),
                                        enum_span: span,
                                        variant: String::from(member),
                                        variant_span: span,
                                        args: taken_args,
                                    });
                                    return Ok(Ty::Enum {
                                        index,
                                        words: layout.total_words(),
                                    });
                                }
                            }
                            if let Some(entry) =
                                self.find_associated_function(target, member, span)?
                            {
                                let ret = self.invoke_associated_function(&entry, args, span)?;
                                *callee = entry.function_key.clone();
                                return Ok(ret);
                            }
                            return Err(Diagnostic::new(
                                format!(
                                    "no associated function `{member}` found for type `{}`",
                                    self.env.type_name(target)
                                ),
                                span,
                            ));
                        }
                        if let Some((prefix, member)) = callee.rsplit_once("::")
                            && let Some(TypeName::Generic(template)) = self
                                .env
                                .names
                                .resolve_type_path(&self.current_module, prefix, span)?
                        {
                            let Some(expected_ty) = expected else {
                                return Err(Diagnostic::new(
                                    format!(
                                        "cannot infer type arguments for associated function `{prefix}::{member}`; add a type annotation"
                                    ),
                                    span,
                                ));
                            };
                            let matches_template = match expected_ty {
                                Ty::Struct { index, .. } => {
                                    self.env.ensure_struct(index as usize, span)?;
                                    self.env.structs[index as usize].template.as_deref()
                                        == Some(template.as_str())
                                }
                                Ty::Enum { index, .. } => {
                                    self.env.ensure_enum(index as usize, span)?;
                                    self.env.enums[index as usize].template.as_deref()
                                        == Some(template.as_str())
                                }
                                _ => false,
                            };
                            if !matches_template {
                                return Err(Diagnostic::new(
                                    format!(
                                        "expected type `{}` is not an instance of `{template}`",
                                        self.env.type_name(expected_ty)
                                    ),
                                    span,
                                ));
                            }
                            if let Some(entry) =
                                self.find_associated_function(expected_ty, member, span)?
                            {
                                let ret = self.invoke_associated_function(&entry, args, span)?;
                                *callee = entry.function_key.clone();
                                return Ok(ret);
                            }
                            return Err(Diagnostic::new(
                                format!(
                                    "no associated function `{member}` found for type `{}`",
                                    self.env.type_name(expected_ty)
                                ),
                                span,
                            ));
                        }
                        Err(Diagnostic::new(
                            format!("unknown function `{callee}`"),
                            span,
                        ))
                    }
                }
            }
            ExprKind::Unary { op, operand } => {
                match op {
                    UnaryOp::Neg => {
                        // `-128` is a valid `i8` literal even though `128` alone is not.
                        if let ExprKind::Int(value) = operand.kind {
                            let ty = expected_int.unwrap_or(Ty::I64);
                            let Ty::Int(int) = ty else {
                                unreachable!("expected_int is an integer type")
                            };
                            if !int.is_signed() {
                                return Err(Diagnostic::new(
                                    format!("cannot apply unary `-` to type `{}`", int.name()),
                                    span,
                                ));
                            }
                            if !int.fits_literal(value, true) {
                                return Err(Diagnostic::new(
                                    format!(
                                        "integer literal `-{value}` does not fit `{}`",
                                        int.name()
                                    ),
                                    span,
                                ));
                            }
                            operand.ty = ty;
                            return Ok(ty);
                        }
                        let operand_ty =
                            self.check_expr(operand, expected.filter(|ty| ty.is_int()))?;
                        if operand_ty == Ty::Never {
                            return Ok(expected_int.unwrap_or(Ty::I64));
                        }
                        match operand_ty {
                            Ty::Int(int) if int.is_signed() => Ok(operand_ty),
                            other => Err(Diagnostic::new(
                                format!(
                                    "cannot apply unary `-` to type `{}`",
                                    self.type_name(other)
                                ),
                                operand.span,
                            )),
                        }
                    }
                    UnaryOp::Not => {
                        let operand_ty = self.check_expr(operand, expected)?;
                        if operand_ty == Ty::Never {
                            return Ok(expected.unwrap_or(Ty::I64));
                        }
                        match operand_ty {
                            Ty::Bool | Ty::Int(_) => Ok(operand_ty),
                            other => Err(Diagnostic::new(
                                format!(
                                    "cannot apply unary `!` to type `{}`",
                                    self.type_name(other)
                                ),
                                operand.span,
                            )),
                        }
                    }
                }
            }
            ExprKind::Field {
                base,
                field,
                field_span,
            } => {
                let original_ty = self.check_place_expr(base)?;
                let mut base_ty = original_ty;
                while let Ty::Ref { inner, .. } = base_ty {
                    base_ty = self.env.type_table[inner as usize];
                }
                let Ty::Struct { index, .. } = base_ty else {
                    return Err(Diagnostic::new(
                        format!(
                            "field access requires a struct, found `{}`",
                            self.type_name(original_ty)
                        ),
                        base.span,
                    ));
                };
                let def = self.env.struct_layout(index);
                match def.field(field) {
                    Some(field_def) => {
                        if !self.field_is_visible(def, field_def) {
                            return Err(Diagnostic::new(
                                format!("field `{field}` of struct `{}` is private", def.name),
                                *field_span,
                            ));
                        }
                        Ok(field_def.ty)
                    }
                    None => Err(Diagnostic::new(
                        format!("struct `{}` has no field `{}`", def.name, field),
                        *field_span,
                    )),
                }
            }
            ExprKind::StructLiteral {
                name,
                name_span,
                fields,
            } => {
                let type_ref = if name == "Self" {
                    match self.current_type_params.get("Self").copied() {
                        Some(Ty::Struct { index, .. }) => {
                            Some(TypeName::Concrete(TypeRef::Struct(index)))
                        }
                        Some(other) => {
                            return Err(Diagnostic::new(
                                format!("`Self` is `{}`, not a struct", self.type_name(other)),
                                *name_span,
                            ));
                        }
                        None => {
                            return Err(Diagnostic::new(
                                "`Self` is only available inside an `impl` block",
                                *name_span,
                            ));
                        }
                    }
                } else {
                    self.env
                        .names
                        .resolve_type_path(&self.current_module, name, *name_span)?
                };
                let index = match type_ref {
                    Some(TypeName::Concrete(TypeRef::Struct(index))) => index,
                    Some(TypeName::Concrete(TypeRef::Enum(_))) => {
                        return Err(Diagnostic::new(
                            format!("`{name}` is an enum, not a struct"),
                            *name_span,
                        ));
                    }
                    Some(TypeName::Generic(template)) => {
                        match self.env.names.generic_types.get(&template) {
                            Some((GenericTypeKind::Struct, _)) => {
                                return self.infer_generic_struct_literal(
                                    &template, fields, expected, *name_span,
                                );
                            }
                            _ => {
                                return Err(Diagnostic::new(
                                    format!("`{name}` is an enum, not a struct"),
                                    *name_span,
                                ));
                            }
                        }
                    }
                    None => {
                        return Err(Diagnostic::new(
                            format!("unknown struct `{name}`"),
                            *name_span,
                        ));
                    }
                };
                let structure = self.env.struct_layout(index).clone();
                let mut seen: BTreeMap<String, ()> = BTreeMap::new();
                for init in fields.iter_mut() {
                    if seen.insert(init.name.clone(), ()).is_some() {
                        return Err(Diagnostic::new(
                            format!(
                                "field `{}` specified more than once in `{}` initializer",
                                init.name, structure.name
                            ),
                            init.name_span,
                        ));
                    }
                    let Some(field_def) = structure.field(&init.name) else {
                        return Err(Diagnostic::new(
                            format!("struct `{}` has no field `{}`", structure.name, init.name),
                            init.name_span,
                        ));
                    };
                    if !self.field_is_visible(&structure, field_def) {
                        return Err(Diagnostic::new(
                            format!(
                                "field `{}` of struct `{}` is private",
                                init.name, structure.name
                            ),
                            init.name_span,
                        ));
                    }
                    let field_ty = field_def.ty;
                    self.check_expr(&mut init.value, Some(field_ty))?;
                }
                for field_def in &structure.fields {
                    if !seen.contains_key(&field_def.name) {
                        return Err(Diagnostic::new(
                            format!(
                                "missing field `{}` in initializer of `{}`",
                                field_def.name, structure.name
                            ),
                            *name_span,
                        ));
                    }
                }
                Ok(Ty::Struct {
                    index,
                    words: structure.total_words,
                })
            }
            ExprKind::EnumValue {
                enum_name,
                enum_span,
                variant,
                variant_span,
                args,
            } => {
                let Some(type_ref) = self.env.names.resolve_type_path(
                    &self.current_module,
                    enum_name,
                    *enum_span,
                )?
                else {
                    return Err(Diagnostic::new(
                        format!("unknown enum `{enum_name}`"),
                        *enum_span,
                    ));
                };
                let TypeName::Concrete(TypeRef::Enum(index)) = type_ref else {
                    return Err(Diagnostic::new(
                        format!("`{enum_name}` is a struct, not an enum"),
                        *enum_span,
                    ));
                };
                let layout = self.env.enum_layout(index).clone();
                let Some(variant_index) = layout.variant_index(variant) else {
                    return Err(Diagnostic::new(
                        format!("enum `{}` has no variant `{variant}`", layout.name),
                        *variant_span,
                    ));
                };
                let variant_layout = &layout.variants[variant_index];
                if args.len() != variant_layout.fields.len() {
                    return Err(Diagnostic::new(
                        format!(
                            "variant `{enum_name}::{variant}` takes {} value(s) but {} were supplied",
                            variant_layout.fields.len(),
                            args.len()
                        ),
                        span,
                    ));
                }
                for (argument, field_ty) in args.iter_mut().zip(&variant_layout.fields) {
                    self.check_expr(argument, Some(*field_ty))?;
                }
                Ok(Ty::Enum {
                    index,
                    words: layout.total_words(),
                })
            }
            ExprKind::Match { scrutinee, arms } => {
                self.check_match(scrutinee, arms, expected, span)
            }
            ExprKind::ArrayLiteral { elements } => {
                self.check_array_literal(elements, expected, span)
            }
            ExprKind::ArrayRepeat {
                value,
                count,
                count_span,
            } => self.check_array_repeat(value, *count, *count_span, expected, span),
            ExprKind::Index { base, index } => {
                let base_ty = self.check_place_expr(base)?;
                let (element_ty, literal_length) = match base_ty {
                    Ty::Array {
                        element, length, ..
                    } => (self.env.type_table[element as usize], Some(length)),
                    Ty::Slice { element, .. } => (self.env.type_table[element as usize], None),
                    other => {
                        return Err(Diagnostic::new(
                            format!(
                                "indexing requires an array or slice, found `{}`",
                                self.type_name(other)
                            ),
                            base.span,
                        ));
                    }
                };
                self.check_expr(index, Some(Ty::Int(IntType::Usize)))?;
                if let (Some(length), ExprKind::Int(value)) = (literal_length, &index.kind)
                    && *value >= u64::from(length)
                {
                    return Err(Diagnostic::new(
                        format!("index `{value}` out of bounds for array of length {length}"),
                        index.span,
                    ));
                }
                Ok(element_ty)
            }
            ExprKind::Deref { expr: inner } => {
                let operand_ty = self.check_place_expr(inner)?;
                match operand_ty {
                    Ty::Ref { inner: target, .. } => Ok(self.env.type_table[target as usize]),
                    Ty::Str => Err(Diagnostic::new("cannot dereference `str`", inner.span)),
                    other => Err(Diagnostic::new(
                        format!(
                            "cannot dereference values of type `{}`",
                            self.type_name(other)
                        ),
                        inner.span,
                    )),
                }
            }
            ExprKind::Ref {
                mutable,
                expr: inner,
            } => {
                let inner_ty = self.check_place_expr(inner)?;
                if inner_ty == Ty::Str {
                    let message = if *mutable {
                        "mutable references to `str` are not supported"
                    } else {
                        "`str` is already a borrowed string; pass it by value"
                    };
                    return Err(Diagnostic::new(message, inner.span));
                }
                if matches!(inner_ty, Ty::Unit | Ty::Never) {
                    return Err(Diagnostic::new(
                        format!(
                            "cannot take a reference to a value of type `{}`",
                            self.type_name(inner_ty)
                        ),
                        inner.span,
                    ));
                }
                if matches!(inner_ty, Ty::Dyn { .. }) {
                    return Err(Diagnostic::new(
                        "cannot take a reference to a trait object",
                        inner.span,
                    ));
                }
                if *mutable {
                    self.check_place_mutability(inner)
                        .map_err(|failure| self.mutable_reference_error(failure, inner.span))?;
                }
                if let Some((root, name)) = self.place_root(inner) {
                    self.check_borrow_create(&root, &name, *mutable, inner.span)?;
                    self.record_loan(root, *mutable);
                }
                // `&array` in a slice-typed context builds a fat pointer
                // (data pointer, length); otherwise it is a `&T` reference.
                // The slice keeps the borrow's real region, not the expected
                // type's (which may be an erased `Infer`).
                if let Some(
                    expected_ty @ Ty::Slice {
                        element,
                        mutable: slice_mutable,
                        ..
                    },
                ) = expected
                    && let Ty::Array {
                        element: array_element,
                        ..
                    } = inner_ty
                    && array_element == element
                    && *mutable == slice_mutable
                {
                    let region = self.borrow_region(inner);
                    return Ok(set_top_region(expected_ty, region));
                }
                // `&value` in a `&dyn Trait` context builds a fat pointer
                // (data pointer, vtable pointer).
                if let Some(
                    expected_ty @ Ty::Dyn {
                        trait_index,
                        mutable: dyn_mutable,
                        ..
                    },
                ) = expected
                    && *mutable == dyn_mutable
                {
                    let trait_key = self.env.trait_keys[trait_index as usize].clone();
                    if !self.type_implements_trait(&trait_key, inner_ty, span, 0)? {
                        return Err(Diagnostic::new(
                            format!(
                                "type `{}` does not implement trait `{trait_key}`",
                                self.type_name(inner_ty)
                            ),
                            inner.span,
                        ));
                    }
                    let methods = self.resolve_vtable_methods(&trait_key, inner_ty, span)?;
                    self.dyn_vtables.insert((trait_index, inner_ty), methods);
                    // The fat pointer keeps the borrow's real region, not the
                    // expected type's (which may be an erased `Infer`).
                    let region = self.borrow_region(inner);
                    return Ok(set_top_region(expected_ty, region));
                }
                let region = self.borrow_region(inner);
                make_ref_type(&mut self.env.type_table, inner_ty, *mutable, region, span)
            }
            ExprKind::Len { base } => {
                let base_ty = self.check_place_expr(base)?;
                match base_ty {
                    Ty::Array { .. } | Ty::Slice { .. } | Ty::Str => Ok(Ty::Int(IntType::Usize)),
                    other => Err(Diagnostic::new(
                        format!(
                            "`.len()` is only supported on arrays, slices, and `str`, found `{}`",
                            self.type_name(other)
                        ),
                        base.span,
                    )),
                }
            }
            ExprKind::Cast {
                expr: inner,
                target,
            } => {
                let target_ty = self.resolve_type(target)?;
                if !target_ty.is_int() {
                    return Err(Diagnostic::new(
                        format!("cannot cast to type `{}`", self.type_name(target_ty)),
                        target.span,
                    ));
                }
                // A plain literal source prefers the target type when it fits
                // there, otherwise falls back to i64 (or u64 for very large
                // literals) so `0x1ff as u8` and `0xffff_ffff_ffff_ffff as u64`
                // are both representable before truncation.
                let inner_expected = match (&inner.kind, target_ty) {
                    (ExprKind::Int(value), Ty::Int(target)) => {
                        if target.fits_literal(*value, false) {
                            Some(target_ty)
                        } else if IntType::I64.fits_literal(*value, false) {
                            Some(Ty::I64)
                        } else {
                            Some(Ty::Int(IntType::U64))
                        }
                    }
                    _ => None,
                };
                let source_ty = self.check_expr(inner, inner_expected)?;
                match source_ty {
                    Ty::Bool | Ty::Int(_) | Ty::Never => Ok(target_ty),
                    other => Err(Diagnostic::new(
                        format!("cannot cast from type `{}`", self.type_name(other)),
                        inner.span,
                    )),
                }
            }
            ExprKind::Binary { op, lhs, rhs } => self.check_binary(*op, lhs, rhs, expected_int),
            ExprKind::MethodCall {
                receiver,
                method,
                method_span,
                args,
            } => self.check_method_call(receiver, method, *method_span, args, replacement, span),
            ExprKind::DynCall { .. } => {
                unreachable!("dynamic calls are produced by the checker")
            }
        }
    }

    /// Type-checks a `match` expression: validates patterns against the
    /// scrutinee type, binds payload variables per arm, checks exhaustiveness,
    /// and unifies arm result types.
    /// Checks an array literal `[e1, e2, ...]`.
    fn check_array_literal(
        &mut self,
        elements: &mut [Expr],
        expected: Option<Ty>,
        span: Span,
    ) -> Result<Ty, Diagnostic> {
        if elements.is_empty() {
            return Err(Diagnostic::new(
                "array literals need at least one element",
                span,
            ));
        }
        let expected_element = match expected {
            Some(
                expected_ty @ Ty::Array {
                    element, length, ..
                },
            ) => {
                if elements.len() != length as usize {
                    return Err(Diagnostic::new(
                        format!(
                            "array literal has {} element(s) but type `{}` expects {length}",
                            elements.len(),
                            self.type_name(expected_ty)
                        ),
                        span,
                    ));
                }
                Some(self.env.type_table[element as usize])
            }
            _ => None,
        };
        let element_ty = match expected_element {
            Some(element_ty) => {
                for element in elements.iter_mut() {
                    self.check_expr(element, Some(element_ty))?;
                }
                element_ty
            }
            None => {
                // Find a non-literal element to drive inference so `[1, x]`
                // with `x: u8` types the literal as `u8`; all-literal arrays
                // default to `i64` (Rust's integer default here). The
                // inference pass is rolled back before the real pass so
                // loans and move marks from it do not poison the second
                // check of the same expression.
                let loans_start = self.loans.len();
                let moved_before = self.moved_places.clone();
                let mut inferred: Option<Ty> = None;
                for element in elements.iter_mut() {
                    if is_literal_expr(element) {
                        continue;
                    }
                    let ty = self.check_expr(element, None)?;
                    if ty != Ty::Never {
                        inferred = Some(ty);
                        break;
                    }
                }
                self.loans.truncate(loans_start);
                self.moved_places = moved_before;
                let element_ty = inferred.unwrap_or(Ty::I64);
                for element in elements.iter_mut() {
                    self.check_expr(element, Some(element_ty))?;
                }
                element_ty
            }
        };
        if matches!(element_ty, Ty::Unit | Ty::Never) {
            return Err(Diagnostic::new(
                format!(
                    "array element type `{}` is not supported",
                    self.type_name(element_ty)
                ),
                span,
            ));
        }
        let length = elements.len() as u64;
        let words = elements.len() * element_ty.words();
        if words > MAX_RETURN_WORDS {
            return Err(Diagnostic::new(
                format!("array occupies {words} words; rustz supports at most {MAX_RETURN_WORDS}"),
                span,
            ));
        }
        let element = intern_type(&mut self.env.type_table, element_ty);
        Ok(Ty::Array {
            element,
            length: length as u32,
            words,
        })
    }

    /// Checks an array repeat literal `[value; N]`.
    fn check_array_repeat(
        &mut self,
        value: &mut Expr,
        count: u64,
        count_span: Span,
        expected: Option<Ty>,
        span: Span,
    ) -> Result<Ty, Diagnostic> {
        if count == 0 {
            return Err(Diagnostic::new(
                "array length must be at least 1",
                count_span,
            ));
        }
        let expected_element = match expected {
            Some(
                expected_ty @ Ty::Array {
                    element, length, ..
                },
            ) => {
                if count != u64::from(length) {
                    return Err(Diagnostic::new(
                        format!(
                            "array repeat has length {count} but type `{}` expects {length}",
                            self.type_name(expected_ty)
                        ),
                        span,
                    ));
                }
                Some(self.env.type_table[element as usize])
            }
            _ => None,
        };
        let element_ty = self.check_expr(value, expected_element)?;
        if matches!(element_ty, Ty::Unit | Ty::Never) {
            return Err(Diagnostic::new(
                format!(
                    "array element type `{}` is not supported",
                    self.type_name(element_ty)
                ),
                value.span,
            ));
        }
        let count_usize = usize::try_from(count)
            .map_err(|_| Diagnostic::new("array length is too large", count_span))?;
        let words = count_usize
            .checked_mul(element_ty.words())
            .ok_or_else(|| Diagnostic::new("array is too large", span))?;
        if words > MAX_RETURN_WORDS {
            return Err(Diagnostic::new(
                format!("array occupies {words} words; rustz supports at most {MAX_RETURN_WORDS}"),
                span,
            ));
        }
        let element = intern_type(&mut self.env.type_table, element_ty);
        Ok(Ty::Array {
            element,
            length: count as u32,
            words,
        })
    }

    /// Validates a pattern against a value type and collects immutable bindings.
    fn check_pattern(
        &self,
        pattern: &Pattern,
        ty: Ty,
        bindings: &mut Vec<(String, Ty)>,
        seen: &mut BTreeMap<String, ()>,
    ) -> Result<(), Diagnostic> {
        match pattern {
            Pattern::Wildcard => Ok(()),
            Pattern::Binding { name, span } => {
                if seen.insert(name.clone(), ()).is_some() {
                    return Err(Diagnostic::new(
                        format!("binding `{name}` appears more than once in this pattern"),
                        *span,
                    ));
                }
                bindings.push((name.clone(), ty));
                Ok(())
            }
            Pattern::Bool {
                span: pattern_span, ..
            } => {
                if ty != Ty::Bool {
                    return Err(Diagnostic::new(
                        format!(
                            "`bool` pattern does not match scrutinee type `{}`",
                            self.type_name(ty)
                        ),
                        *pattern_span,
                    ));
                }
                Ok(())
            }
            Pattern::Int {
                value,
                negated,
                span: pattern_span,
            } => {
                let Ty::Int(int) = ty else {
                    return Err(Diagnostic::new(
                        format!(
                            "integer pattern does not match scrutinee type `{}`",
                            self.type_name(ty)
                        ),
                        *pattern_span,
                    ));
                };
                if !int.fits_literal(*value, *negated) {
                    return Err(Diagnostic::new(
                        format!("integer pattern does not fit `{}`", int.name()),
                        *pattern_span,
                    ));
                }
                Ok(())
            }
            Pattern::Enum {
                enum_name,
                enum_span,
                variant,
                variant_span,
                args,
                span: pattern_span,
            } => {
                let Ty::Enum { index, .. } = ty else {
                    return Err(Diagnostic::new(
                        format!(
                            "enum pattern `{enum_name}::{variant}` does not match scrutinee type `{}`",
                            self.type_name(ty)
                        ),
                        *pattern_span,
                    ));
                };
                let Some(type_ref) = self.env.names.resolve_type_path(
                    &self.current_module,
                    enum_name,
                    *enum_span,
                )?
                else {
                    return Err(Diagnostic::new(
                        format!("unknown enum `{enum_name}`"),
                        *enum_span,
                    ));
                };
                let TypeName::Concrete(TypeRef::Enum(resolved_index)) = type_ref else {
                    if let TypeName::Generic(template) = &type_ref
                        && matches!(
                            self.env.names.generic_types.get(template),
                            Some((GenericTypeKind::Enum, _))
                        )
                    {
                        let layout = self.env.enum_layout(index).clone();
                        if layout.template.as_deref() != Some(template.as_str()) {
                            return Err(Diagnostic::new(
                                format!(
                                    "enum pattern `{enum_name}::{variant}` does not match scrutinee type `{}`",
                                    layout.name
                                ),
                                *pattern_span,
                            ));
                        }
                        let Some(variant_index) = layout.variant_index(variant) else {
                            return Err(Diagnostic::new(
                                format!("enum `{}` has no variant `{variant}`", layout.name),
                                *variant_span,
                            ));
                        };
                        let variant_layout = &layout.variants[variant_index];
                        if args.len() != variant_layout.fields.len() {
                            return Err(Diagnostic::new(
                                format!(
                                    "variant `{enum_name}::{variant}` has {} payload value(s) but pattern binds {}",
                                    variant_layout.fields.len(),
                                    args.len()
                                ),
                                *pattern_span,
                            ));
                        }
                        for (argument, field_ty) in args.iter().zip(&variant_layout.fields) {
                            self.check_pattern(argument, *field_ty, bindings, seen)?;
                        }
                        return Ok(());
                    }
                    return Err(Diagnostic::new(
                        format!("`{enum_name}` is a struct, not an enum"),
                        *enum_span,
                    ));
                };
                let layout = self.env.enum_layout(index).clone();
                if resolved_index != index {
                    return Err(Diagnostic::new(
                        format!(
                            "enum pattern `{enum_name}::{variant}` does not match scrutinee type `{}`",
                            layout.name
                        ),
                        *pattern_span,
                    ));
                }
                let Some(variant_index) = layout.variant_index(variant) else {
                    return Err(Diagnostic::new(
                        format!("enum `{}` has no variant `{variant}`", layout.name),
                        *variant_span,
                    ));
                };
                let variant_layout = &layout.variants[variant_index];
                if args.len() != variant_layout.fields.len() {
                    return Err(Diagnostic::new(
                        format!(
                            "variant `{enum_name}::{variant}` has {} payload value(s) but pattern binds {}",
                            variant_layout.fields.len(),
                            args.len()
                        ),
                        *pattern_span,
                    ));
                }
                for (argument, field_ty) in args.iter().zip(&variant_layout.fields) {
                    self.check_pattern(argument, *field_ty, bindings, seen)?;
                }
                Ok(())
            }
            Pattern::Array {
                elements,
                span: pattern_span,
            } => {
                let Ty::Array {
                    element, length, ..
                } = ty
                else {
                    return Err(Diagnostic::new(
                        format!(
                            "array pattern does not match scrutinee type `{}`",
                            self.type_name(ty)
                        ),
                        *pattern_span,
                    ));
                };
                if elements.len() != length as usize {
                    return Err(Diagnostic::new(
                        format!(
                            "array pattern has {} element(s) but type `{}` has {length}",
                            elements.len(),
                            self.type_name(ty)
                        ),
                        *pattern_span,
                    ));
                }
                let element_ty = self.env.type_table[element as usize];
                for pattern in elements {
                    self.check_pattern(pattern, element_ty, bindings, seen)?;
                }
                Ok(())
            }
            Pattern::Struct {
                name,
                name_span,
                fields,
                span: pattern_span,
            } => {
                let Ty::Struct { index, .. } = ty else {
                    return Err(Diagnostic::new(
                        format!(
                            "struct pattern `{name}` does not match scrutinee type `{}`",
                            self.type_name(ty)
                        ),
                        *pattern_span,
                    ));
                };
                let Some(type_ref) =
                    self.env
                        .names
                        .resolve_type_path(&self.current_module, name, *name_span)?
                else {
                    return Err(Diagnostic::new(
                        format!("unknown struct `{name}`"),
                        *name_span,
                    ));
                };
                let layout = self.env.struct_layout(index).clone();
                match type_ref {
                    TypeName::Concrete(TypeRef::Struct(resolved_index)) => {
                        if resolved_index != index {
                            return Err(Diagnostic::new(
                                format!(
                                    "struct pattern `{name}` does not match scrutinee type `{}`",
                                    layout.name
                                ),
                                *name_span,
                            ));
                        }
                    }
                    TypeName::Concrete(TypeRef::Enum(_)) => {
                        return Err(Diagnostic::new(
                            format!("`{name}` is an enum, not a struct"),
                            *name_span,
                        ));
                    }
                    TypeName::Generic(template) => {
                        if !matches!(
                            self.env.names.generic_types.get(&template),
                            Some((GenericTypeKind::Struct, _))
                        ) {
                            return Err(Diagnostic::new(
                                format!("`{name}` is an enum, not a struct"),
                                *name_span,
                            ));
                        }
                        if layout.template.as_deref() != Some(template.as_str()) {
                            return Err(Diagnostic::new(
                                format!(
                                    "struct pattern `{name}` does not match scrutinee type `{}`",
                                    layout.name
                                ),
                                *name_span,
                            ));
                        }
                    }
                }
                let mut seen_fields: BTreeMap<String, ()> = BTreeMap::new();
                for field in fields {
                    let Some(field_layout) = layout.field(&field.name) else {
                        return Err(Diagnostic::new(
                            format!("struct `{name}` has no field `{}`", field.name),
                            field.name_span,
                        ));
                    };
                    if !self.field_is_visible(&layout, field_layout) {
                        return Err(Diagnostic::new(
                            format!(
                                "field `{}` of struct `{}` is private",
                                field.name, layout.name
                            ),
                            field.name_span,
                        ));
                    }
                    if seen_fields.insert(field.name.clone(), ()).is_some() {
                        return Err(Diagnostic::new(
                            format!(
                                "field `{}` is matched more than once in this pattern",
                                field.name
                            ),
                            field.name_span,
                        ));
                    }
                    let field_ty = field_layout.ty;
                    self.check_pattern(&field.pattern, field_ty, bindings, seen)?;
                }
                Ok(())
            }
        }
    }

    fn check_match(
        &mut self,
        scrutinee: &mut Expr,
        arms: &mut [MatchArm],
        expected: Option<Ty>,
        span: Span,
    ) -> Result<Ty, Diagnostic> {
        let scrutinee_ty = self.check_expr(scrutinee, None)?;
        if !matches!(
            scrutinee_ty,
            Ty::Bool | Ty::Int(_) | Ty::Enum { .. } | Ty::Struct { .. } | Ty::Array { .. }
        ) {
            return Err(Diagnostic::new(
                format!(
                    "cannot match on values of type `{}`",
                    self.type_name(scrutinee_ty)
                ),
                scrutinee.span,
            ));
        }
        if arms.is_empty() {
            return Err(Diagnostic::new("match must have at least one arm", span));
        }

        let mut covered_variants: Vec<bool> = match scrutinee_ty {
            Ty::Enum { index, .. } => {
                alloc::vec![false; self.env.enum_layout(index).variants.len()]
            }
            _ => Vec::new(),
        };
        let mut covered_true = false;
        let mut covered_false = false;
        let mut has_irrefutable = false;
        let mut inferred: Option<Ty> = None;
        let mut rows: Vec<Vec<Pattern>> = Vec::with_capacity(arms.len());

        for arm in arms.iter_mut() {
            match &arm.pattern {
                Pattern::Wildcard | Pattern::Binding { .. } => has_irrefutable = true,
                Pattern::Enum { variant, .. } => {
                    if let Ty::Enum { index, .. } = scrutinee_ty
                        && let Some(variant_index) =
                            self.env.enum_layout(index).variant_index(variant)
                    {
                        covered_variants[variant_index] = true;
                    }
                }
                Pattern::Bool { value, .. } => {
                    if *value {
                        covered_true = true;
                    } else {
                        covered_false = true;
                    }
                }
                Pattern::Int { .. } | Pattern::Struct { .. } | Pattern::Array { .. } => {}
            }

            let mut bindings = Vec::new();
            let mut seen = BTreeMap::new();
            self.check_pattern(&arm.pattern, scrutinee_ty, &mut bindings, &mut seen)?;
            rows.push(alloc::vec![arm.pattern.clone()]);

            self.push_scope();
            {
                let scope = self.scopes.last_mut().expect("a scope is open");
                for (name, ty) in &bindings {
                    let id = self.next_var_id;
                    self.next_var_id += 1;
                    scope.insert(
                        name.clone(),
                        Var {
                            ty: *ty,
                            mutable: false,
                            id,
                        },
                    );
                }
            }
            let arm_expected = expected.or(inferred);
            let arm_ty = match &mut arm.body {
                MatchBody::Expr(expr) => self.check_expr(expr, arm_expected)?,
                MatchBody::Block(block) => {
                    self.check_block(block)?;
                    if let Some(arm_expected) = arm_expected {
                        self.expect_type(Ty::Unit, arm_expected, block.span)?;
                    }
                    Ty::Unit
                }
            };
            self.pop_scope();
            if inferred.is_none() && arm_ty != Ty::Never {
                inferred = Some(arm_ty);
            }
        }

        let result_ty = match expected {
            Some(expected) => expected,
            None => inferred.unwrap_or(Ty::Never),
        };

        // Shallow diagnostics first (missing top-level variants/bools/integer
        // wildcard), then recursive matrix coverage for nested patterns.
        if !has_irrefutable {
            match scrutinee_ty {
                Ty::Enum { index, .. } => {
                    let layout = self.env.enum_layout(index);
                    for (variant, covered) in layout.variants.iter().zip(&covered_variants) {
                        if !covered {
                            return Err(Diagnostic::new(
                                format!(
                                    "non-exhaustive match: variant `{}::{}` is not covered",
                                    layout.name, variant.name
                                ),
                                span,
                            ));
                        }
                    }
                }
                Ty::Bool => {
                    if !covered_true || !covered_false {
                        let missing = if !covered_true { "true" } else { "false" };
                        return Err(Diagnostic::new(
                            format!("non-exhaustive match: `{missing}` is not covered"),
                            span,
                        ));
                    }
                }
                Ty::Int(_) => {
                    return Err(Diagnostic::new(
                        "non-exhaustive match on an integer: add a wildcard `_` arm",
                        span,
                    ));
                }
                _ => {}
            }
        }
        if !pattern_matrix_exhaustive(&rows, &[scrutinee_ty], &self.env) {
            return Err(Diagnostic::new(
                "non-exhaustive match: add more arms or a wildcard `_` arm",
                span,
            ));
        }
        Ok(result_ty)
    }

    fn check_binary(
        &mut self,
        op: BinOp,
        lhs: &mut Expr,
        rhs: &mut Expr,
        expected_int: Option<Ty>,
    ) -> Result<Ty, Diagnostic> {
        match op {
            BinOp::And | BinOp::Or => {
                self.check_expr(lhs, Some(Ty::Bool))?;
                self.check_expr(rhs, Some(Ty::Bool))?;
                Ok(Ty::Bool)
            }
            BinOp::Add
            | BinOp::Sub
            | BinOp::Mul
            | BinOp::Div
            | BinOp::Rem
            | BinOp::BitAnd
            | BinOp::BitOr
            | BinOp::BitXor => {
                let lhs_ty = self.check_expr(lhs, expected_int)?;
                if lhs_ty == Ty::Never {
                    let rhs_ty = self.check_expr(rhs, None)?;
                    if rhs_ty != Ty::Never && !rhs_ty.is_int() {
                        return Err(Diagnostic::new(
                            format!("expected an integer, found `{}`", self.type_name(rhs_ty)),
                            rhs.span,
                        ));
                    }
                    return Ok(expected_int.unwrap_or(Ty::I64));
                }
                if !lhs_ty.is_int() {
                    return Err(Diagnostic::new(
                        format!("expected an integer, found `{}`", self.type_name(lhs_ty)),
                        lhs.span,
                    ));
                }
                self.check_expr(rhs, Some(lhs_ty))?;
                Ok(lhs_ty)
            }
            BinOp::Shl | BinOp::Shr => {
                // The shifted value's type determines the result; the shift
                // amount may be any integer type (Rust allows mixed widths).
                let lhs_ty = self.check_expr(lhs, expected_int)?;
                if lhs_ty == Ty::Never {
                    let rhs_ty = self.check_expr(rhs, None)?;
                    if rhs_ty != Ty::Never && !rhs_ty.is_int() {
                        return Err(Diagnostic::new(
                            format!(
                                "shift amount must be an integer, found `{}`",
                                self.type_name(rhs_ty)
                            ),
                            rhs.span,
                        ));
                    }
                    return Ok(expected_int.unwrap_or(Ty::I64));
                }
                if !lhs_ty.is_int() {
                    return Err(Diagnostic::new(
                        format!("expected an integer, found `{}`", self.type_name(lhs_ty)),
                        lhs.span,
                    ));
                }
                let rhs_ty = self.check_expr(rhs, None)?;
                if rhs_ty != Ty::Never && !rhs_ty.is_int() {
                    return Err(Diagnostic::new(
                        format!(
                            "shift amount must be an integer, found `{}`",
                            self.type_name(rhs_ty)
                        ),
                        rhs.span,
                    ));
                }
                Ok(lhs_ty)
            }
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                // Let a literal on the left adopt the right operand's type so
                // `2 < x` works when `x: u8`.
                let operand_ty = if is_literal_expr(lhs) && !is_literal_expr(rhs) {
                    let rhs_ty = self.check_expr(rhs, None)?;
                    self.check_expr(lhs, Some(rhs_ty))?;
                    rhs_ty
                } else {
                    let lhs_ty = self.check_expr(lhs, None)?;
                    if lhs_ty == Ty::Never {
                        self.check_expr(rhs, None)?;
                        return Ok(Ty::Bool);
                    }
                    self.check_expr(rhs, Some(lhs_ty))?;
                    lhs_ty
                };
                match op {
                    BinOp::Eq | BinOp::Ne => match operand_ty {
                        Ty::Bool | Ty::Int(_) | Ty::Never => Ok(Ty::Bool),
                        Ty::Str => Err(Diagnostic::new(
                            "`str` values cannot be compared in rustz 0.1",
                            lhs.span,
                        )),
                        other => Err(Diagnostic::new(
                            format!("cannot compare values of type `{}`", self.type_name(other)),
                            lhs.span,
                        )),
                    },
                    _ => match operand_ty {
                        Ty::Int(_) | Ty::Never => Ok(Ty::Bool),
                        other => Err(Diagnostic::new(
                            format!(
                                "ordering comparisons require integer operands, found `{}`",
                                self.type_name(other)
                            ),
                            lhs.span,
                        )),
                    },
                }
            }
        }
    }
}

/// Recursive pattern-matrix exhaustiveness check.
///
/// `rows` holds one row per match arm and `column_types` the type of each
/// column (initially just the scrutinee). Specializing on a column type:
///
/// - `bool`: check both `true` and `false`;
/// - integers and `str`: only an irrefutable pattern (wildcard/binding) covers
///   every value, so only those rows contribute;
/// - enums: check every variant, expanding enum patterns into their payload
///   patterns and wildcard/binding patterns into wildcards;
/// - structs: expand struct patterns into one column per field in declaration
///   order (unspecified fields become wildcards).
///
/// The matrix is exhaustive when every reachable specialization has at least
/// one row and no column remains.
fn pattern_matrix_exhaustive(rows: &[Vec<Pattern>], column_types: &[Ty], env: &TypeEnv) -> bool {
    // Specialization expands patterns and column types together, so every row
    // must have exactly one pattern per column type.
    debug_assert!(rows.iter().all(|row| row.len() == column_types.len()));
    let Some(&column_ty) = column_types.first() else {
        return !rows.is_empty();
    };
    let rest_types = &column_types[1..];
    match column_ty {
        Ty::Bool => {
            for value in [true, false] {
                let mut specialized = Vec::new();
                for row in rows {
                    let matches = match &row[0] {
                        Pattern::Wildcard | Pattern::Binding { .. } => true,
                        Pattern::Bool {
                            value: expected, ..
                        } => *expected == value,
                        _ => false,
                    };
                    if matches {
                        specialized.push(row[1..].to_vec());
                    }
                }
                if !pattern_matrix_exhaustive(&specialized, rest_types, env) {
                    return false;
                }
            }
            true
        }
        Ty::Int(_) | Ty::Str | Ty::Ref { .. } | Ty::Slice { .. } | Ty::Dyn { .. } => {
            let specialized: Vec<Vec<Pattern>> = rows
                .iter()
                .filter(|row| matches!(&row[0], Pattern::Wildcard | Pattern::Binding { .. }))
                .map(|row| row[1..].to_vec())
                .collect();
            pattern_matrix_exhaustive(&specialized, rest_types, env)
        }
        Ty::Array {
            element, length, ..
        } => {
            let element_ty = env.type_table[element as usize];
            let mut new_types = alloc::vec![element_ty; length as usize];
            new_types.extend_from_slice(rest_types);
            let mut specialized = Vec::new();
            for row in rows {
                match &row[0] {
                    Pattern::Wildcard | Pattern::Binding { .. } => {
                        let mut new_row = alloc::vec![Pattern::Wildcard; length as usize];
                        new_row.extend(row[1..].iter().cloned());
                        specialized.push(new_row);
                    }
                    Pattern::Array { elements, .. } => {
                        let mut new_row = elements.clone();
                        new_row.extend(row[1..].iter().cloned());
                        specialized.push(new_row);
                    }
                    _ => {}
                }
            }
            pattern_matrix_exhaustive(&specialized, &new_types, env)
        }
        Ty::Enum { index, .. } => {
            let layout = env.enum_layout(index);
            for variant in &layout.variants {
                let arity = variant.fields.len();
                let mut specialized = Vec::new();
                for row in rows {
                    match &row[0] {
                        Pattern::Wildcard | Pattern::Binding { .. } => {
                            let mut new_row = alloc::vec![Pattern::Wildcard; arity];
                            new_row.extend(row[1..].iter().cloned());
                            specialized.push(new_row);
                        }
                        Pattern::Enum {
                            variant: name,
                            args,
                            ..
                        } if name == &variant.name => {
                            let mut new_row = args.clone();
                            new_row.extend(row[1..].iter().cloned());
                            specialized.push(new_row);
                        }
                        _ => {}
                    }
                }
                let mut new_types = variant.fields.clone();
                new_types.extend_from_slice(rest_types);
                if !pattern_matrix_exhaustive(&specialized, &new_types, env) {
                    return false;
                }
            }
            true
        }
        Ty::Struct { index, .. } => {
            let layout = env.struct_layout(index);
            let mut new_types: Vec<Ty> = layout.fields.iter().map(|field| field.ty).collect();
            new_types.extend_from_slice(rest_types);
            let mut specialized = Vec::new();
            for row in rows {
                match &row[0] {
                    Pattern::Wildcard | Pattern::Binding { .. } => {
                        let mut new_row = alloc::vec![Pattern::Wildcard; layout.fields.len()];
                        new_row.extend(row[1..].iter().cloned());
                        specialized.push(new_row);
                    }
                    Pattern::Struct { fields, .. } => {
                        let mut new_row = Vec::with_capacity(layout.fields.len() + row.len() - 1);
                        for field_layout in &layout.fields {
                            match fields.iter().find(|spec| spec.name == field_layout.name) {
                                Some(spec) => new_row.push(spec.pattern.clone()),
                                None => new_row.push(Pattern::Wildcard),
                            }
                        }
                        new_row.extend(row[1..].iter().cloned());
                        specialized.push(new_row);
                    }
                    _ => {}
                }
            }
            pattern_matrix_exhaustive(&specialized, &new_types, env)
        }
        Ty::Unit | Ty::Never => {
            let specialized: Vec<Vec<Pattern>> = rows.iter().map(|row| row[1..].to_vec()).collect();
            pattern_matrix_exhaustive(&specialized, rest_types, env)
        }
    }
}

/// Collects the canonical keys of items referenced by `expr` for dependency
/// ordering. The descent mirrors [`const_eval::evaluate`]: node kinds it
/// rejects cannot read item values, so their subtrees are not scanned.
/// Unresolvable names are skipped; the normal check path reports them.
fn collect_item_dependencies(
    expr: &Expr,
    module: &str,
    names: &NameTables,
    deps: &mut Vec<(String, Span)>,
) {
    match &expr.kind {
        ExprKind::Var(name) => {
            if let Ok(Some(ValueTarget::Item(canonical))) =
                names.resolve_value_path(module, name, expr.span)
            {
                deps.push((canonical, expr.span));
            }
        }
        ExprKind::Unary { operand, .. } => {
            collect_item_dependencies(operand, module, names, deps);
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            collect_item_dependencies(lhs, module, names, deps);
            collect_item_dependencies(rhs, module, names, deps);
        }
        ExprKind::Cast { expr: inner, .. } => {
            collect_item_dependencies(inner, module, names, deps);
        }
        ExprKind::StructLiteral { fields, .. } => {
            for field in fields {
                collect_item_dependencies(&field.value, module, names, deps);
            }
        }
        ExprKind::EnumValue { args, .. } => {
            for argument in args {
                collect_item_dependencies(argument, module, names, deps);
            }
        }
        ExprKind::ArrayLiteral { elements } => {
            for element in elements {
                collect_item_dependencies(element, module, names, deps);
            }
        }
        ExprKind::ArrayRepeat { value, .. } => {
            collect_item_dependencies(value, module, names, deps);
        }
        ExprKind::Field { base, .. } | ExprKind::Len { base } => {
            collect_item_dependencies(base, module, names, deps);
        }
        ExprKind::Index { base, index } => {
            collect_item_dependencies(base, module, names, deps);
            collect_item_dependencies(index, module, names, deps);
        }
        ExprKind::Int(_)
        | ExprKind::Bool(_)
        | ExprKind::Str(_)
        | ExprKind::Call { .. }
        | ExprKind::MethodCall { .. }
        | ExprKind::Match { .. }
        | ExprKind::Ref { .. }
        | ExprKind::Deref { .. }
        | ExprKind::DynCall { .. } => {}
    }
}

/// Depth-first visit for [`Checker::item_evaluation_order`]. `state` holds
/// 0 = unvisited, 1 = on the current DFS stack, 2 = emitted.
fn visit_item(
    index: usize,
    items: &[Item],
    dependencies: &[Vec<(String, Span)>],
    index_of: &BTreeMap<String, usize>,
    state: &mut [u8],
    order: &mut Vec<usize>,
) -> Result<(), Diagnostic> {
    match state[index] {
        2 => return Ok(()),
        1 => {
            return Err(Diagnostic::new(
                "cyclic dependency between items",
                items[index].name_span,
            ));
        }
        _ => {}
    }
    state[index] = 1;
    for (dependency, dep_span) in &dependencies[index] {
        let Some(&dependency_index) = index_of.get(dependency) else {
            continue;
        };
        if state[dependency_index] == 1 {
            return Err(Diagnostic::new(
                "cyclic dependency between items",
                *dep_span,
            ));
        }
        visit_item(
            dependency_index,
            items,
            dependencies,
            index_of,
            state,
            order,
        )?;
    }
    state[index] = 2;
    order.push(index);
    Ok(())
}

/// True when `expr` is an integer literal, optionally negated.
fn is_literal_expr(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Int(_) => true,
        ExprKind::Unary {
            op: UnaryOp::Neg,
            operand,
        } => matches!(operand.kind, ExprKind::Int(_)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_source;

    fn analyze_source(source: &str) -> Result<Analysis, Diagnostic> {
        let mut program = parse_source(source).expect("source parses");
        analyze(&mut program)
    }

    fn error(source: &str) -> Diagnostic {
        analyze_source(source).err().expect("analysis fails")
    }

    #[test]
    fn accepts_well_typed_program() {
        let analysis = analyze_source(
            "fn add(a: i64, b: i64) -> i64 { return a + b; } fn main() -> i64 { return add(1, 2); }",
        )
        .expect("program checks");
        assert_eq!(analysis.main_ret, Ty::I64);
        assert_eq!(analysis.signatures["add"].ret, Ty::I64);
    }

    #[test]
    fn rejects_duplicate_functions() {
        let error = error("fn main() {} fn main() {}");
        assert!(error.message.contains("defined more than once"));
    }

    #[test]
    fn rejects_redefined_builtin() {
        let error = error("fn __write(a: i64, b: str) -> i64 { return 0; } fn main() {}");
        assert!(error.message.contains("cannot be redefined"));
    }

    #[test]
    fn rejects_user_start_function() {
        let error = error("fn _start() {} fn main() {}");
        assert!(error.message.contains("reserved"));
    }

    #[test]
    fn requires_main() {
        let error = error("fn helper() {}");
        assert!(error.message.contains("no entry point"));
    }

    #[test]
    fn rejects_main_item() {
        let error = error("const main: i64 = 1;");
        assert!(error.message.contains("must be a function"));
    }

    #[test]
    fn rejects_main_parameters() {
        let error = error("fn main(argc: i64) {}");
        assert!(error.message.contains("must not take parameters"));
    }

    #[test]
    fn rejects_main_string_return() {
        let error = error("fn main() -> str { return \"x\"; }");
        assert!(error.message.contains("must return"));
    }

    #[test]
    fn rejects_main_u8_return() {
        let error = error("fn main() -> u8 { return 1; }");
        assert!(error.message.contains("must return"));
    }

    #[test]
    fn rejects_missing_return() {
        let error = error("fn main() -> i64 { let x = 1; }");
        assert!(error.message.contains("may finish without returning"));
    }

    #[test]
    fn rejects_return_without_value_in_value_returning_function() {
        let error = error("fn main() -> i64 { return; }");
        assert!(error.message.contains("without a value"));
    }

    #[test]
    fn accepts_never_returning_function() {
        analyze_source("fn die() -> ! { __exit(1); } fn main() { die(); }")
            .expect("diverging function checks");
    }

    #[test]
    fn accepts_infinite_loop_as_diverging() {
        analyze_source("fn spin() -> i64 { loop { } } fn main() { spin(); }")
            .expect("loop without break diverges");
    }

    #[test]
    fn accepts_loop_returning_from_function() {
        analyze_source("fn main() -> i64 { loop { return 1; } }").expect("loop returns");
    }

    #[test]
    fn rejects_never_function_that_returns() {
        let error = error("fn die() -> ! { return; } fn main() {}");
        assert!(error.message.contains("without a value"));
    }

    #[test]
    fn rejects_never_function_that_falls_through() {
        let error = error("fn die() -> ! { } fn main() {}");
        assert!(error.message.contains("returns `!`"));
    }

    #[test]
    fn rejects_immutable_assignment() {
        let error = error("fn main() { let x = 1; x = 2; }");
        assert!(error.message.contains("let mut"));
    }

    #[test]
    fn accepts_mutable_assignment() {
        analyze_source("fn main() { let mut x = 1; x = x + 1; }").expect("checks");
    }

    #[test]
    fn rejects_unknown_variable() {
        let error = error("fn main() { return y; }");
        assert!(error.message.contains("unknown variable `y`"));
    }

    #[test]
    fn rejects_shadowing_in_same_scope() {
        let error = error("fn main() { let x = 1; let x = 2; }");
        assert!(error.message.contains("already defined"));
    }

    #[test]
    fn allows_shadowing_in_nested_scope() {
        analyze_source("fn main() { let x = 1; if true { let x = 2; } }").expect("checks");
    }

    #[test]
    fn locals_shadow_items() {
        let analysis = analyze_source("const X: i64 = 1; fn main() { let X: i64 = 2; }")
            .expect("local shadows item");
        assert!(analysis.items.contains_key("X"));
    }

    #[test]
    fn rejects_type_mismatch() {
        let error = error("fn main() { let x: i64 = true; }");
        assert!(error.message.contains("expected `i64`, found `bool`"));
    }

    #[test]
    fn rejects_non_bool_condition() {
        let error = error("fn main() { if 1 { } }");
        assert!(error.message.contains("expected `bool`, found `i64`"));
    }

    #[test]
    fn rejects_unknown_function_and_wrong_arity() {
        assert!(error("fn main() { nope(); }")
            .message
            .contains("unknown function"));
        assert!(error("fn f(a: i64) {} fn main() { f(); }")
            .message
            .contains("1 argument(s) but 0"));
    }

    #[test]
    fn infers_literal_types_from_context() {
        let analysis = analyze_source(
            "const LIMIT: u8 = 200; fn main() -> i64 { let x: u8 = LIMIT; let y: u32 = 0xffff_ffff; let z: i8 = -128; return 0; }",
        )
        .expect("literals adapt to expected types");
        assert_eq!(
            analysis.items["LIMIT"].ty,
            Ty::Int(crate::types::IntType::U8)
        );
    }

    #[test]
    fn rejects_literal_out_of_range() {
        let diagnostic = error("fn main() { let x: u8 = 256; }");
        assert!(diagnostic.message.contains("does not fit `u8`"));
        let diagnostic = error("fn main() { let x: i8 = 128; }");
        assert!(diagnostic.message.contains("does not fit `i8`"));
        let diagnostic = error("fn main() { let x: i8 = -129; }");
        assert!(diagnostic.message.contains("does not fit `i8`"));
        let diagnostic = error("fn main() { let x: u8 = -1; }");
        assert!(diagnostic
            .message
            .contains("cannot apply unary `-` to type `u8`"));
    }

    #[test]
    fn rejects_negation_of_unsigned() {
        let error = error("fn main() { let a: u8 = 1; let b = -a; }");
        assert!(error
            .message
            .contains("cannot apply unary `-` to type `u8`"));
    }

    #[test]
    fn rejects_mismatched_integer_operands() {
        let error = error("fn main() { let a: u8 = 1; let b: u16 = 2; let c = a + b; }");
        assert!(error.message.contains("expected `u8`, found `u16`"));
    }

    #[test]
    fn literal_on_left_adopts_right_operand_type() {
        analyze_source("fn main() { let x: u8 = 5; let b = 2 < x; }").expect("checks");
    }

    #[test]
    fn rejects_bool_ordering() {
        let error = error("fn main() { let b = true < false; }");
        assert!(error
            .message
            .contains("ordering comparisons require integer"));
    }

    #[test]
    fn rejects_str_comparison() {
        let error = error("fn main() { let a = \"x\" == \"y\"; }");
        assert!(error.message.contains("cannot be compared"));
    }

    #[test]
    fn rejects_invalid_casts() {
        analyze_source("fn main() { let x = true as i64; }").expect("bool casts to int");
        assert!(error("fn main() { let x = 1 as bool; }")
            .message
            .contains("cannot cast to type `bool`"));
        assert!(error("fn main() { let s = \"x\"; let x = s as i64; }")
            .message
            .contains("cannot cast from type `str`"));
    }

    #[test]
    fn rejects_break_and_continue_outside_loops() {
        assert!(error("fn main() { break; }")
            .message
            .contains("outside of a loop"));
        assert!(error("fn main() { continue; }")
            .message
            .contains("outside of a loop"));
    }

    #[test]
    fn rejects_too_many_argument_words() {
        let error = error("fn f(a: str, b: str, c: str, d: i64) {} fn main() { }");
        assert!(error.message.contains("argument words"));
    }

    #[test]
    fn rejects_never_parameter_and_variable_types() {
        assert!(error("fn f(a: !) {} fn main() {}")
            .message
            .contains("parameter"));
        assert!(error("fn main() { let x: ! = __exit(1); }")
            .message
            .contains("variable type"));
    }

    #[test]
    fn rejects_unknown_type() {
        let error = error("fn main() -> u128 { }");
        assert!(error.message.contains("unknown type `u128`"));
    }

    #[test]
    fn diverging_expression_makes_branch_diverge() {
        let analysis =
            analyze_source("fn main() -> i64 { if true { return 1; } else { return 2; } }")
                .expect("both branches return");
        assert_eq!(analysis.main_ret, Ty::I64);
    }

    #[test]
    fn rejects_item_type_errors_and_duplicates() {
        assert!(error("const X: () = 1; fn main() {}")
            .message
            .contains("items must have a value type"));
        assert!(error("const X: i64 = 1; const X: i64 = 2; fn main() {}")
            .message
            .contains("defined more than once"));
        assert!(error("fn X() {} const X: i64 = 1; fn main() {}")
            .message
            .contains("already defined as a function"));
    }

    #[test]
    fn rejects_assignment_to_const_and_immutable_static() {
        assert!(error("const X: i64 = 1; fn main() { X = 2; }")
            .message
            .contains("cannot assign to constant"));
        assert!(error("static X: i64 = 1; fn main() { X = 2; }")
            .message
            .contains("immutable static"));
    }

    #[test]
    fn allows_assignment_to_static_mut() {
        analyze_source("static mut X: i64 = 1; fn main() { X = X + 1; }").expect("checks");
    }

    #[test]
    fn computes_struct_field_word_offsets() {
        let analysis = analyze_source("struct Mixed { a: u8, text: str, b: i64 } fn main() {}")
            .expect("checks");
        assert_eq!(analysis.structs.len(), 1);
        let structure = &analysis.structs[0];
        assert_eq!(structure.name, "Mixed");
        assert_eq!(structure.total_words, 4);
        assert_eq!(structure.field("a").unwrap().word_offset, 0);
        assert_eq!(structure.field("text").unwrap().word_offset, 1);
        assert_eq!(structure.field("b").unwrap().word_offset, 3);
    }

    #[test]
    fn supports_nested_struct_layouts() {
        let analysis = analyze_source(
            "struct Inner { a: i64, b: i64 } struct Outer { head: u8, inner: Inner, tail: str } fn main() {}",
        )
        .expect("checks");
        let outer = &analysis.structs[1];
        assert_eq!(outer.total_words, 1 + 2 + 2);
        assert_eq!(outer.field("inner").unwrap().word_offset, 1);
        assert_eq!(outer.field("tail").unwrap().word_offset, 3);
    }

    #[test]
    fn rejects_recursive_struct_types() {
        let diagnostic = error("struct Node { next: Node } fn main() {}");
        assert!(diagnostic.message.contains("recursive type"));
        let diagnostic = error("struct A { b: B } struct B { a: A } fn main() {}");
        assert!(diagnostic.message.contains("recursive type"));
    }

    #[test]
    fn rejects_invalid_struct_definitions() {
        assert!(error("struct Empty { } fn main() {}")
            .message
            .contains("at least one field"));
        assert!(error("struct Point { x: i64, x: i64 } fn main() {}")
            .message
            .contains("defined more than once"));
        assert!(
            error("struct Point { x: i64 } struct Point { y: i64 } fn main() {}")
                .message
                .contains("defined more than once")
        );
        assert!(error("struct i64 { x: i64 } fn main() {}")
            .message
            .contains("conflicts with a built-in type"));
        assert!(error("struct Bad { x: () } fn main() {}")
            .message
            .contains("cannot have type `()`"));
        assert!(error("struct Bad { x: Missing } fn main() {}")
            .message
            .contains("unknown type `Missing`"));
    }

    #[test]
    fn checks_struct_literals_and_field_access() {
        analyze_source(
            "struct Point { x: i64, y: i64 } fn main() { let p = Point { x: 1, y: 2 }; let sum = p.x + p.y; }",
        )
        .expect("checks");
        analyze_source(
            "struct Point { x: u8, y: i64 } fn main() { let p: Point = Point { y: 2, x: 1 }; }",
        )
        .expect("field order is free and literals adapt to field types");
    }

    #[test]
    fn rejects_invalid_struct_literals() {
        assert!(
            error("struct P { x: i64 } fn main() { let p = Q { x: 1 }; }")
                .message
                .contains("unknown struct `Q`")
        );
        assert!(
            error("struct P { x: i64 } fn main() { let p = P { x: 1, x: 2 }; }")
                .message
                .contains("specified more than once")
        );
        assert!(
            error("struct P { x: i64 } fn main() { let p = P { y: 1 }; }")
                .message
                .contains("has no field `y`")
        );
        assert!(
            error("struct P { x: i64, y: i64 } fn main() { let p = P { x: 1 }; }")
                .message
                .contains("missing field `y`")
        );
        assert!(
            error("struct P { x: i64 } fn main() { let p = P { x: true }; }")
                .message
                .contains("expected `i64`, found `bool`")
        );
    }

    #[test]
    fn rejects_invalid_field_access() {
        assert!(error("fn main() { let x = 1; let y = x.inner; }")
            .message
            .contains("field access requires a struct, found `i64`"));
        assert!(
            error("struct P { x: i64 } fn main() { let p = P { x: 1 }; let y = p.z; }")
                .message
                .contains("struct `P` has no field `z`")
        );
    }

    #[test]
    fn supports_struct_parameters_and_returns() {
        let analysis = analyze_source(
            "struct Point { x: i64, y: i64 } fn add(a: Point, b: Point) -> Point { return Point { x: a.x + b.x, y: a.y + b.y }; } fn main() -> i64 { let p = add(Point { x: 1, y: 2 }, Point { x: 3, y: 4 }); return p.x + p.y; }",
        )
        .expect("struct params and returns check");
        assert_eq!(analysis.signatures["add"].params.len(), 2);
        assert_eq!(analysis.signatures["add"].argument_words(), 4);
        assert_eq!(analysis.signatures["add"].ret.words(), 2);
    }

    #[test]
    fn rejects_structs_larger_than_six_words() {
        let diagnostic = error(
            "struct Big { a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64 } fn main() {}",
        );
        assert!(diagnostic.message.contains("occupies 7 words"));
        assert!(diagnostic.message.contains("at most 6"));
    }

    #[test]
    fn rejects_struct_items_and_discarded_struct_values() {
        analyze_source("struct P { x: i64 } const C: P = P { x: 1 }; fn main() {}")
            .expect("struct constants are supported");
        assert!(error("struct P { x: i64 } fn main() { P { x: 1 }; }")
            .message
            .contains("cannot be discarded"));
    }

    #[test]
    fn checks_field_assignment_mutability() {
        analyze_source(
            "struct P { x: i64, y: str } fn main() { let mut p = P { x: 1, y: \"a\" }; p.x = 2; p.y = \"b\"; }",
        )
        .expect("mutable struct fields are assignable");
        assert!(
            error("struct P { x: i64 } fn main() { let p = P { x: 1 }; p.x = 2; }")
                .message
                .contains("field of immutable variable `p`")
        );
    }

    #[test]
    fn supports_nested_field_access_and_copy() {
        analyze_source(
            "struct Inner { value: i64 } struct Outer { inner: Inner, flag: bool } fn main() { let mut o = Outer { inner: Inner { value: 1 }, flag: true }; let v = o.inner.value; o.inner.value = v + 1; let copy = o.inner; let w = copy.value; }",
        )
        .expect("nested structs check");
    }

    #[test]
    fn struct_type_mismatch_names_both_structs() {
        let error =
            error("struct A { x: i64 } struct B { x: i64 } fn main() { let a: A = B { x: 1 }; }");
        assert!(error.message.contains("expected `A`, found `B`"));
    }

    #[test]
    fn computes_enum_layouts_and_payload_offsets() {
        let analysis =
            analyze_source("enum Shape { Empty, Circle(i64), Rect(u8, str) } fn main() {}")
                .expect("checks");
        let layout = &analysis.enums[analysis.enums.len() - 1];
        assert_eq!(layout.name, "Shape");
        assert_eq!(layout.variants.len(), 3);
        assert_eq!(layout.max_payload_words, 3);
        assert_eq!(layout.total_words(), 4);
        assert_eq!(layout.variants[1].field_offsets, alloc::vec![1]);
        assert_eq!(layout.variants[2].field_offsets, alloc::vec![1, 2]);
    }

    #[test]
    fn prelude_defines_option_and_result_in_compile() {
        // The concrete non-generic Option/Result enums are injected by
        // `crate::compile`; verify the prelude parses to both enums.
        let prelude = crate::parser::parse_source(crate::PRELUDE).expect("prelude parses");
        let names: Vec<&str> = prelude
            .enums
            .iter()
            .map(|definition| definition.name.as_str())
            .collect();
        assert!(names.contains(&"Option"));
        assert!(names.contains(&"Result"));
    }

    #[test]
    fn rejects_invalid_enum_definitions() {
        assert!(error("enum Empty { } fn main() {}")
            .message
            .contains("at least one variant"));
        assert!(error("enum E { A, A } fn main() {}")
            .message
            .contains("defined more than once"));
        assert!(error("enum i64 { A } fn main() {}")
            .message
            .contains("conflicts with a built-in type"));
        assert!(error("struct E { x: i64 } enum E { A } fn main() {}")
            .message
            .contains("defined more than once"));
        assert!(
            error("enum Option { None } enum Option { Some(i64) } fn main() {}")
                .message
                .contains("defined more than once")
        );
        assert!(error("enum E { A(E) } fn main() {}")
            .message
            .contains("recursive type"));
        assert!(error("struct S { e: E } enum E { A(S) } fn main() {}")
            .message
            .contains("recursive type"));
        assert!(
            error("enum E { A(i64, i64, i64, i64, i64, i64) } fn main() {}")
                .message
                .contains("at most 6")
        );
        assert!(error("enum E { A(()) } fn main() {}")
            .message
            .contains("cannot have type `()`"));
    }

    #[test]
    fn checks_enum_construction_and_payload_types() {
        analyze_source(
            "enum Option { None, Some(i64) } fn main() { let a = Option::None; let b: Option = Option::Some(7); }",
        )
        .expect("checks");
        analyze_source("enum Byte { Value(u8) } fn main() { let b: Byte = Byte::Value(250); }")
            .expect("literal adapts to payload type");
        assert!(error("enum E { A(i64) } fn main() { let x = E::A(true); }")
            .message
            .contains("expected `i64`, found `bool`"));
        assert!(error("enum E { A(i64) } fn main() { let x = E::A(1, 2); }")
            .message
            .contains("takes 1 value(s) but 2"));
        assert!(error("enum E { A } fn main() { let x = E::B; }")
            .message
            .contains("has no variant `B`"));
        assert!(error("fn main() { let x = Missing::A; }")
            .message
            .contains("unresolved path `Missing::A`"));
    }

    #[test]
    fn checks_match_on_enums_with_bindings() {
        let analysis = analyze_source(
            "enum Option { None, Some(i64) } fn unwrap_or(opt: Option, fallback: i64) -> i64 { return match opt { Option::Some(value) => value, Option::None => fallback }; } fn main() -> i64 { return unwrap_or(Option::Some(3), 0); }",
        )
        .expect("enum params and returns and match expressions check");
        assert_eq!(analysis.signatures["unwrap_or"].params[0].words(), 2);
    }

    #[test]
    fn accepts_option_and_result_shapes() {
        let analysis = analyze_source(
            "enum Option { None, Some(i64) } enum Result { Ok(i64), Err(i64) } fn check(value: i64) -> Result { if value > 0 { return Result::Ok(value); } return Result::Err(-1); } fn main() -> i64 { let result = check(2); let value = match result { Result::Ok(v) => v, Result::Err(code) => code }; return match Option::Some(value) { Option::Some(v) => v, Option::None => 0 }; }",
        )
        .expect("Option/Result-shaped enums check");
        assert_eq!(analysis.enums.len(), 2);
    }

    #[test]
    fn checks_struct_payloads_and_nested_enums() {
        analyze_source(
            "struct Point { x: i64, y: i64 } enum Option { None, Some(Point) } fn main() -> i64 { let opt = Option::Some(Point { x: 1, y: 2 }); return match opt { Option::Some(p) => p.x + p.y, Option::None => 0 }; }",
        )
        .expect("struct payloads check");
        analyze_source(
            "enum Inner { A(i64), B } enum Outer { Wrap(Inner), Empty } fn main() -> i64 { let outer = Outer::Wrap(Inner::A(5)); return match outer { Outer::Wrap(inner) => match inner { Inner::A(v) => v, Inner::B => 0 }, Outer::Empty => 0 }; }",
        )
        .expect("nested enums with two-level match check");
    }

    #[test]
    fn rejects_non_exhaustive_matches() {
        assert!(
            error("enum E { A, B } fn main() { let x = match E::A { E::A => 1 }; }")
                .message
                .contains("variant `E::B` is not covered")
        );
        assert!(error("fn main() { let x = match true { true => 1 }; }")
            .message
            .contains("`false` is not covered"));
        assert!(error("fn main() { let x = match 1 { 1 => 2 }; }")
            .message
            .contains("non-exhaustive match on an integer"));
        analyze_source("enum E { A, B } fn main() { let x = match E::A { E::A => 1, _ => 2 }; }")
            .expect("wildcard covers remaining variants");
    }

    #[test]
    fn rejects_invalid_match_patterns() {
        analyze_source(
            "struct P { x: i64 } fn main() { let p = P { x: 1 }; let v = match p { _ => 1 }; }",
        )
        .expect("struct scrutinees are matchable with patterns");
        assert!(
            error("fn main() { let s = \"a\"; let v = match s { _ => 1 }; }")
                .message
                .contains("cannot match on values of type `str`")
        );
        assert!(
            error("enum E { A } fn main() { let x = match E::A { E::A(a) => 1 }; }")
                .message
                .contains("has 0 payload value(s) but pattern binds 1")
        );
        assert!(
            error("enum E { A(i64) } fn main() { let x = match E::A(1) { E::A => 1 }; }")
                .message
                .contains("has 1 payload value(s) but pattern binds 0")
        );
        assert!(error(
            "enum E { A(i64, i64) } fn main() { let x = match E::A(1, 2) { E::A(v, v) => v }; }"
        )
        .message
        .contains("appears more than once"));
        assert!(
            error("enum E { A } fn main() { let x = match E::A { E::B => 1 }; }")
                .message
                .contains("has no variant `B`")
        );
        assert!(
            error("enum E { A } enum F { B } fn main() { let x = match E::A { F::B => 1 }; }")
                .message
                .contains("does not match scrutinee type `E`")
        );
        assert!(
            error("enum E { A } fn main() { let x = match E::A { true => 1, _ => 2 }; }")
                .message
                .contains("`bool` pattern does not match scrutinee type `E`")
        );
        assert!(
            error("enum E { A } fn main() { let x = match E::A { 1 => 1, _ => 2 }; }")
                .message
                .contains("integer pattern does not match scrutinee type `E`")
        );
        assert!(
            error("fn main() { let x: u8 = 5; let y = match x { 300 => 1, _ => 2 }; }")
                .message
                .contains("integer pattern does not fit")
        );
        assert!(
            error("enum E { A } fn main() { let x = match 1 { true => 1, _ => 2 }; }")
                .message
                .contains("`bool` pattern does not match scrutinee type `i64`")
        );
    }

    #[test]
    fn rejects_match_arm_and_result_errors() {
        assert!(
            error("fn main() { let x = match true { true => 1, false => true }; }")
                .message
                .contains("expected `i64`, found `bool`")
        );
        assert!(error(
            "fn main() { let x: i64 = match true { true => { let z = 1; } false => 0 }; }"
        )
        .message
        .contains("expected `i64`, found `()`"));
        analyze_source(
            "struct P { x: i64 } fn main() { let p = match true { true => P { x: 1 }, false => P { x: 2 } }; }",
        )
        .expect("match expressions can produce struct values");
        assert!(error("struct P { x: i64 } fn main() { let p: i64 = match true { true => P { x: 1 }, false => P { x: 2 } }; }")
            .message
            .contains("expected `i64`, found `P`"));
        assert!(error("enum E { A } fn main() { let x = match E::A { }; }")
            .message
            .contains("at least one arm"));
        assert!(error(
            "enum E { A(i64) } fn main() { let x = match E::A(1) { E::A(v) => { v = 2; } }; }"
        )
        .message
        .contains("immutable variable `v`"));
    }

    #[test]
    fn supports_struct_patterns_in_match() {
        analyze_source(
            "struct Point { x: i64, y: i64 } fn main() -> i64 { let p = Point { x: 1, y: 2 }; let a = match p { Point { x, y } => x + y }; let b = match p { Point { x: 1, y } => y, _ => 0 }; return a + b; }",
        )
        .expect("struct patterns check");
    }

    #[test]
    fn supports_nested_patterns_and_rejects_incomplete_ones() {
        analyze_source(
            "enum Inner { Value(i64), Empty } enum Outer { Wrap(Inner), Nothing } fn describe(o: Outer) -> i64 { return match o { Outer::Wrap(Inner::Value(v)) => v, Outer::Wrap(Inner::Empty) => 0, Outer::Nothing => -1 }; } fn main() {}",
        )
        .expect("nested patterns check");
        assert!(
            error(
                "enum Inner { A, B } enum Outer { Wrap(Inner), Empty } fn main() { let x = match Outer::Wrap(Inner::A) { Outer::Wrap(Inner::A) => 1, Outer::Empty => 2 }; }"
            )
            .message
            .contains("non-exhaustive match")
        );
    }

    #[test]
    fn nested_pattern_exhaustiveness_accepts_fully_covered_combinations() {
        analyze_source(
            "enum Inner { A, B } enum Outer { Wrap(Inner), Empty } fn main() { let x = match Outer::Wrap(Inner::A) { Outer::Wrap(Inner::A) => 1, Outer::Wrap(Inner::B) => 2, Outer::Empty => 3 }; }",
        )
        .expect("both Inner variants are covered for Outer::Wrap");
    }

    #[test]
    fn supports_if_let() {
        analyze_source(
            "enum Option { None, Some(i64) } fn pick(opt: Option) -> i64 { if let Option::Some(value) = opt { return value; } else { return 0; } } fn main() {}",
        )
        .expect("if let with else checks");
        analyze_source(
            "struct Point { x: i64, y: i64 } fn main() -> i64 { let p = Point { x: 1, y: 2 }; if let Point { x, y } = p { return x + y; } return 0; }",
        )
        .expect("struct pattern in if let checks");
        analyze_source(
            "enum Inner { Value(i64), Empty } enum Outer { Wrap(Inner), Nothing } fn main() -> i64 { let outer = Outer::Wrap(Inner::Value(5)); if let Outer::Wrap(Inner::Value(v)) = outer { return v; } return 0; }",
        )
        .expect("nested pattern in if let checks");
        analyze_source("fn main() { if let 1 = 1 { } else { } }").expect("literal if let checks");
    }

    #[test]
    fn rejects_invalid_if_let() {
        assert!(error("fn main() { let s = \"a\"; if let _ = s { } }")
            .message
            .contains("cannot match on values of type `str`"));
        assert!(
            error("enum Option { None, Some(i64) } fn main() { if let Option::Some(v) = Option::Some(1) { } else { let x = v; } }")
                .message
                .contains("unknown variable `v`")
        );
        assert!(
            error("enum Option { None, Some(i64, i64) } fn main() { if let Option::Some(v, v) = Option::Some(1, 2) { } }")
                .message
                .contains("appears more than once")
        );
    }

    #[test]
    fn match_result_type_is_inferred_from_arms() {
        let analysis = analyze_source(
            "enum Option { None, Some(i64) } fn pick(opt: Option) -> u8 { let value: u8 = match opt { Option::Some(v) => v as u8, Option::None => 0 }; return value; } fn main() {}",
        )
        .expect("checks");
        assert_eq!(analysis.signatures["pick"].ret, Ty::Int(IntType::U8));
    }

    #[test]
    fn enum_parameter_words_are_bounded() {
        let diagnostic =
            error("enum Wide { A(i64, i64, i64, i64, i64) } fn f(a: Wide, b: i64) {} fn main() {}");
        assert!(diagnostic.message.contains("argument words"));
    }

    #[test]
    fn checks_array_types_literals_and_repeat_literals() {
        let analysis = analyze_source(
            "fn make(x: u8) -> [u8; 2] { return [1, x]; } fn zeros() -> [i64; 4] { return [0; 4]; } fn flags() -> [bool; 3] { return [true; 3]; } fn main() {}",
        )
        .expect("array literals check");
        assert_eq!(analysis.signatures["make"].ret.words(), 2);
        assert_eq!(analysis.signatures["zeros"].ret.words(), 4);
        assert_eq!(analysis.signatures["flags"].ret.words(), 3);
        analyze_source(
            "fn main() { let a = [1, 2, 3]; let b: [u8; 4] = [1, 2, 3, 4]; let c = [\"a\", \"b\"]; }",
        )
        .expect("inferred and annotated array literals check");
    }

    #[test]
    fn rejects_invalid_array_types_and_literals() {
        assert!(error("fn main() { let a: [u8; 0] = [1]; }")
            .message
            .contains("array length must be at least 1"));
        assert!(error("fn main() { let a = [1; 0]; }")
            .message
            .contains("array length must be at least 1"));
        assert!(
            error("fn main() { let a: [u8; 7] = [1, 2, 3, 4, 5, 6, 7]; }")
                .message
                .contains("array occupies 7 words")
        );
        assert!(error("fn main() { let a = [1, 2, 3, 4, 5, 6, 7]; }")
            .message
            .contains("array occupies 7 words"));
        assert!(error("fn main() { let a = [1; 7]; }")
            .message
            .contains("array occupies 7 words"));
        assert!(error("fn main() { let a: [(); 2] = [1, 2]; }")
            .message
            .contains("array element type `()` is not supported"));
        assert!(error("fn main() { let a: [u8; 3] = [1, 2]; }")
            .message
            .contains("array literal has 2 element(s) but type `[u8; 3]` expects 3"));
        assert!(
            error("fn main() { let x: u16 = 1; let a: [u8; 2] = [1, x]; }")
                .message
                .contains("expected `u8`, found `u16`")
        );
    }

    #[test]
    fn checks_array_indexing_reads_and_writes() {
        analyze_source(
            "fn get(a: [u8; 3], i: usize) -> u8 { return a[i]; } fn main() { let mut b = [1, 2, 3]; b[0] = 9; let v = b[1]; }",
        )
        .expect("indexing checks");
        analyze_source(
            "fn main() -> i64 { let mut grid: [[u8; 2]; 2] = [[1, 2], [3, 4]]; grid[1][0] = 9; return grid[0][1] as i64 + grid[1][0] as i64; }",
        )
        .expect("nested indexing checks");
        analyze_source(
            "struct Buffer { data: [u8; 3], len: usize } fn main() { let mut b = Buffer { data: [1, 2, 3], len: 0 }; b.data[1] = 7; let v = b.data[0]; }",
        )
        .expect("array struct fields check");
        analyze_source(
            "struct Point { x: i64, y: i64 } fn main() -> i64 { let mut points = [Point { x: 1, y: 2 }, Point { x: 3, y: 4 }]; points[1].x = 9; return points[1].x + points[0].y; }",
        )
        .expect("arrays of structs and element field assignment check");
        analyze_source(
            "enum Payload { Data([u8; 2]), Empty } fn main() -> i64 { let p = Payload::Data([1, 2]); return match p { Payload::Data(a) => a[0] as i64, Payload::Empty => 0 }; }",
        )
        .expect("enum with array payload checks");
        analyze_source(
            "fn main() -> i64 { let a = [1, 2, 3]; return match a { copy => copy[1] }; }",
        )
        .expect("array can be bound in match");
    }

    #[test]
    fn rejects_invalid_array_indexing() {
        assert!(error("fn main() { let x = 5; let y = x[0]; }")
            .message
            .contains("indexing requires an array or slice, found `i64`"));
        assert!(
            error("fn main() { let a = [1, 2]; let i: i64 = 0; let y = a[i]; }")
                .message
                .contains("expected `usize`, found `i64`")
        );
        assert!(error("fn main() { let a = [1, 2, 3]; let y = a[3]; }")
            .message
            .contains("index `3` out of bounds for array of length 3"));
        assert!(error("fn main() { let a = [1, 2, 3]; let y = a[-1]; }")
            .message
            .contains("cannot apply unary `-` to type `usize`"));
        assert!(error("fn main() { let a = [1, 2, 3]; a[0] = 5; }")
            .message
            .contains("cannot assign to an element of immutable variable `a`"));
        assert!(error("fn main() { [1, 2, 3][0] = 4; }")
            .message
            .contains("cannot assign to this place"));
        assert!(
            error("fn main() { let a = [1, 2]; let v = match a { 1 => 0, _ => 1 }; }")
                .message
                .contains("integer pattern does not match scrutinee type `[i64; 2]`")
        );
    }

    #[test]
    fn checks_array_parameters_and_returns() {
        let analysis = analyze_source(
            "fn first(a: [i64; 3]) -> i64 { return a[0]; } fn make() -> [i64; 2] { return [5, 6]; } fn main() -> i64 { let a = make(); let v = first([1, 2, 3]); return a[0] + v; }",
        )
        .expect("arrays can be parameters and returns");
        assert_eq!(analysis.signatures["first"].argument_words(), 3);
        assert_eq!(analysis.signatures["make"].ret.words(), 2);
    }

    #[test]
    fn rejects_recursive_array_types_and_array_items() {
        assert!(error("struct Node { next: [Node; 1] } fn main() {}")
            .message
            .contains("recursive type `Node` is not supported"));
        assert!(error("enum Tree { Node([Tree; 1]), Leaf } fn main() {}")
            .message
            .contains("recursive type `Tree` is not supported"));
        analyze_source("const A: [u8; 2] = [1, 2]; fn main() {}")
            .expect("array constants are supported");
    }

    #[test]
    fn checks_aggregate_const_and_static_items() {
        analyze_source(
            "\
struct Point { x: i64, y: i64 }
enum Status { Idle, Busy(i64) }
const ORIGIN: Point = Point { x: 1, y: 2 };
const TABLE: [i64; 3] = [4, 5, 6];
const BUSY: Status = Status::Busy(9);
static LABEL: str = \"label\";
static mut COUNTER: Point = Point { x: 0, y: 0 };
fn main() -> i64 {
    COUNTER.x = ORIGIN.x + TABLE[1];
    COUNTER.y = LABEL.len() as i64;
    let status_value = match BUSY {
        Status::Busy(v) => v,
        Status::Idle => 0,
    };
    return COUNTER.x + COUNTER.y + status_value;
}",
        )
        .expect("aggregate constants and statics check");
        let analysis = analyze_source(
            "struct Point { x: i64, y: i64 } const P: Point = Point { x: 1, y: 2 }; const X: i64 = P.x; fn main() {}",
        )
        .expect("const field access checks");
        assert_eq!(analysis.item_order.len(), 2);
    }

    #[test]
    fn rejects_invalid_aggregate_items() {
        assert!(error("const R: &i64 = &1; fn main() {}")
            .message
            .contains("items must have a value type"));
        assert!(error("static S: &[i64] = &[1]; fn main() {}")
            .message
            .contains("items must have a value type"));
        assert!(
            error("struct P { x: i64 } const P1: P = P { x: 1 }; fn main() { P1.x = 2; }")
                .message
                .contains("cannot assign to constant")
        );
        assert!(error(
            "const A: [i64; 2] = [1, 2]; const I: usize = 3; const X: i64 = A[I]; fn main() {}"
        )
        .message
        .contains("array index is out of bounds in constant expression"));
    }

    #[test]
    fn items_may_reference_later_declarations() {
        let analysis = analyze_source(
            "\
const A: i64 = B + 1;
const B: i64 = 41;
static C: i64 = A * 2;
fn main() -> i64 { return C; }",
        )
        .expect("forward item references check");
        assert_eq!(analysis.items["A"].value, ConstValue::Int(42));
        assert_eq!(analysis.items["C"].value, ConstValue::Int(84));
    }

    #[test]
    fn rejects_cyclic_item_dependencies() {
        assert!(error("const A: i64 = B; const B: i64 = A; fn main() {}")
            .message
            .contains("cyclic dependency"));
        assert!(error("const A: i64 = A + 1; fn main() {}")
            .message
            .contains("cyclic dependency"));
    }

    #[test]
    fn checks_reference_to_array_parameters() {
        analyze_source(
            "\
fn first(values: &[i64; 4]) -> i64 {
    return (*values)[0];
}
fn main() -> i64 {
    let xs = [1, 2, 3, 4];
    return first(&xs);
}",
        )
        .expect("reference-to-array parameters check");
    }

    #[test]
    fn checks_array_patterns() {
        analyze_source(
            "\
fn first(values: [i64; 3]) -> i64 {
    return match values {
        [first, _, _] => first,
    };
}
fn sum_pair(values: [i64; 2]) -> i64 {
    return match values {
        [a, b] => a + b,
    };
}
fn main() -> i64 {
    let point = Point { data: [3, 4] };
    let from_field = match point {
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
    let literal = match [5, 6] {
        [5, value] => value,
        _ => 0,
    };
    return first([7, 8, 9]) + sum_pair([1, 2]) + from_field + from_enum + nested_sum + literal;
}
struct Point { data: [i64; 2] }
enum Payload { Data([i64; 2]), Empty }",
        )
        .expect("array patterns check");
        analyze_source(
            "fn main() { let values = [1, 2]; let v = match values { [a, b] => a + b }; }",
        )
        .expect("binding array pattern is exhaustive");
        assert!(
            error("fn main() { let values = [1, 2, 3]; let v = match values { [a, b] => a + b, _ => 0 }; }")
                .message
                .contains("array pattern has 2 element(s) but type `[i64; 3]` has 3")
        );
        assert!(
            error("fn main() { let x = 1; let v = match x { [a] => a, _ => 0 }; }")
                .message
                .contains("array pattern does not match scrutinee type `i64`")
        );
        assert!(
            error("fn main() { let values = [1, 2]; let v = match values { [a, a] => a }; }")
                .message
                .contains("appears more than once")
        );
        assert!(
            error("fn main() { let values = [1, 2]; let v = match values { [1, _] => 1 }; }")
                .message
                .contains("non-exhaustive match")
        );
        analyze_source(
            "fn main() { let values = [1, 2]; let v = match values { [1, _] => 1, [_, _] => 2 }; }",
        )
        .expect("all literal-covered array patterns are exhaustive");
    }

    #[test]
    fn rejects_array_operators_and_comparisons() {
        assert!(error("fn main() { let b = [1, 2] == [1, 2]; }")
            .message
            .contains("cannot compare values of type `[i64; 2]`"));
        assert!(error("fn main() { let x = [1, 2] + 1; }")
            .message
            .contains("expected an integer, found `[i64; 2]`"));
        assert!(error("fn main() { let x = [1, 2] as i64; }")
            .message
            .contains("cannot cast from type `[i64; 2]`"));
    }

    #[test]
    fn checks_references_types_and_mutability() {
        analyze_source(
            "fn increment(value: &mut i64) { *value = *value + 1; } fn read(value: &i64) -> i64 { return *value; } fn main() { let mut x = 1; increment(&mut x); let r = &x; let y = read(r); let z = *r; }",
        )
        .expect("references check");
        analyze_source(
            "struct Point { x: i64, y: i64 } fn move_x(point: &mut Point, dx: i64) { (*point).x = (*point).x + dx; } fn main() { let mut p = Point { x: 1, y: 2 }; move_x(&mut p, 3); }",
        )
        .expect("mutable reference to struct checks");
        analyze_source("static MAGIC: i64 = 7; fn main() { let r: &i64 = &MAGIC; let v = *r; }")
            .expect("reference to static checks");
        analyze_source(
            "fn length(text: &str) -> usize { return text.len(); } fn main() { let n = length(\"hello\"); }",
        )
        .expect("&str resolves to str");
    }

    #[test]
    fn rejects_invalid_references() {
        assert!(error("fn main() { let x = 1; let r = &mut x; }")
            .message
            .contains("immutable variable `x`"));
        assert!(error("fn main() { let r = &mut 5; }")
            .message
            .contains("temporary"));
        assert!(error("fn main() { let x = 1; let r = &x; *r = 2; }")
            .message
            .contains("immutable reference"));
        assert!(error("fn main() { let s = \"a\"; let r = &s; }")
            .message
            .contains("already a borrowed string"));
        assert!(error("fn main() { let s = \"a\"; let r = &mut s; }")
            .message
            .contains("mutable references to `str` are not supported"));
        assert!(error("fn main() { let x = 1; let r = &x; let y = r + 1; }")
            .message
            .contains("expected an integer, found `&i64`"));
        assert!(
            error("fn f() -> &'static i64 { let x = 1; return &x; } fn main() {}")
                .message
                .contains("cannot return a reference to a local variable")
        );
        assert!(error("fn f() -> &'static i64 { return &1; } fn main() {}")
            .message
            .contains("cannot return a reference to a temporary value"));
        assert!(error("fn main() { let a: [&i64; 1] = [&1]; }")
            .message
            .contains("array element type `reference` is not supported"));
        assert!(error("fn main() { let x = 1; let r = x.len(); }")
            .message
            .contains("`.len()` is only supported"));
        assert!(error("fn main() { let x = 1; let y = *x; }")
            .message
            .contains("cannot dereference values of type `i64`"));
        assert!(error("fn main() { let s = \"a\"; let y = *s; }")
            .message
            .contains("cannot dereference `str`"));
        assert!(
            error("fn main() { let x = 1; let r = &x; let y = *r; *r = 2; }")
                .message
                .contains("immutable reference")
        );
    }

    #[test]
    fn checks_slices_and_len() {
        analyze_source(
            "fn sum(values: &[i64]) -> i64 { let mut total = 0; let mut i: usize = 0; while i < values.len() { total = total + values[i]; i = i + 1; } return total; } fn main() { let values = [1, 2, 3]; let total = sum(&values); }",
        )
        .expect("immutable slice checks");
        analyze_source(
            "fn fill(values: &mut [i64], value: i64) { let mut i: usize = 0; while i < values.len() { values[i] = value; i = i + 1; } } fn main() { let mut values = [1, 2, 3]; fill(&mut values, 9); }",
        )
        .expect("mutable slice checks");
        analyze_source(
            "fn first(words: &[str]) -> str { return words[0]; } fn main() { let words = [\"a\", \"b\"]; let a = first(&words); }",
        )
        .expect("slice of str checks");
        analyze_source(
            "struct Point { x: i64, y: i64 } fn sum(points: &[Point]) -> i64 { return points[0].x + points[0].y; } fn main() { let points = [Point { x: 1, y: 2 }]; let v = sum(&points); }",
        )
        .expect("slice of struct checks");
        analyze_source(
            "fn main() { let values = [1, 2, 3]; let s: &[i64] = &values; let n = s.len(); let v = s[1]; }",
        )
        .expect("annotated slice local checks");
        analyze_source(
            "fn main() { let text = \"abc\"; let n = text.len(); let m = [1, 2].len(); }",
        )
        .expect("str and array len check");
        analyze_source(
            "fn main() { let mut values = [1, 2, 3]; let s: &mut [i64] = &mut values; s[0] = 9; }",
        )
        .expect("mutable slice local checks");
    }

    #[test]
    fn rejects_invalid_slices() {
        assert!(
            error("fn fill(values: &[i64]) { values[0] = 1; } fn main() {}")
                .message
                .contains("immutable slice")
        );
        assert!(error(
            "fn fill(values: &mut [i64]) {} fn main() { let values = [1, 2]; fill(&mut values); }"
        )
        .message
        .contains("immutable variable `values`"));
        // `-> &[i64]` with no input lifetime cannot be elided.
        assert!(error("fn f() -> &[i64] { } fn main() {}")
            .message
            .contains("missing lifetime specifier"));
        assert!(error("fn f(a: [&[i64]; 1]) {} fn main() {}")
            .message
            .contains("array element type `slice` is not supported"));
        assert!(error(
            "fn sum(values: &[i64]) {} fn main() { let values = [true, false]; sum(&values); }"
        )
        .message
        .contains("expected `&[i64]`, found `&[bool; 2]`"));
        assert!(
            error("fn f(s: &[i64]) { let i: i64 = 0; let v = s[i]; } fn main() {}")
                .message
                .contains("expected `usize`, found `i64`")
        );
        assert!(
            error("fn f(s: &[i64]) {} fn main() { let mut a = [1, 2]; f(&mut a); }")
                .message
                .contains("expected `&[i64]`, found `&mut [i64; 2]`")
        );
    }

    #[test]
    fn checks_while_let_and_for_loops() {
        analyze_source(
            "enum Option { None, Some(i64) } fn main() { let mut next = Option::Some(3); let mut total = 0; while let Option::Some(value) = next { if value == 0 { next = Option::None; } else { next = Option::Some(value - 1); } if value == 1 { continue; } total = total + value; } }",
        )
        .expect("while let with continue checks");
        analyze_source(
            "fn main() { let values = [1, 2, 3]; let mut total = 0; for i in 0..values.len() { total = total + values[i]; } for _ in 0..3 { total = total + 1; } for j in 0..=2 { if j == 1 { continue; } if j == 2 { break; } total = total + j; } }",
        )
        .expect("for ranges check");
        analyze_source("fn main() { let upper: u16 = 3; for i in 0..upper { } }")
            .expect("for loop literal adapts to end type");
    }

    #[test]
    fn rejects_invalid_while_let_and_for() {
        assert!(error("fn main() { let s = \"a\"; while let _ = s { } }")
            .message
            .contains("cannot match on values of type `str`"));
        assert!(error(
            "enum E { A(i64) } fn main() { while let E::A(v) = E::A(1) { } let x = v; }"
        )
        .message
        .contains("unknown variable `v`"));
        assert!(error("fn main() { for i in true..10 { } }")
            .message
            .contains("`for` range bounds must be integers, found `bool`"));
        assert!(error(
            "fn main() { let start: u8 = 1; let end: u16 = 3; for i in start..end { } }"
        )
        .message
        .contains("expected `u8`, found `u16`"));
        assert!(error("fn main() { for i in 0..3 { i = 1; } }")
            .message
            .contains("immutable variable `i`"));
    }

    #[test]
    fn checks_write_byte_builtin() {
        analyze_source("fn main() { let n = __write_byte(1, 65); }").expect("checks");
        assert!(error("fn main() { let n = __write_byte(1, true); }")
            .message
            .contains("expected `i64`, found `bool`"));
        assert!(
            error("fn __write_byte(a: i64, b: i64) -> i64 { return 0; } fn main() {}")
                .message
                .contains("cannot be redefined")
        );
    }

    #[test]
    fn resolves_inline_modules_and_qualified_paths() {
        analyze_source(
            "\
mod math {
    pub fn add(a: i64, b: i64) -> i64 { return a + b; }
    pub const BASE: i64 = 10;
}
fn main() -> i64 {
    return math::add(math::BASE, 5);
}",
        )
        .expect("qualified function and item paths check");
        analyze_source(
            "\
mod alpha {
    pub fn value() -> i64 { return 1; }
}
mod beta {
    pub fn value() -> i64 { return 2; }
}
fn main() -> i64 {
    return alpha::value() + beta::value();
}",
        )
        .expect("same function name in different modules checks");
    }

    #[test]
    fn resolves_nested_modules_and_use_aliases() {
        analyze_source(
            "\
mod outer {
    pub mod inner {
        pub fn value() -> i64 { return 7; }
    }
    use self::inner::value as local_value;
    pub fn twice() -> i64 { return super::root_helper() * 2 + local_value(); }
}
fn root_helper() -> i64 { return 3; }
use outer::inner::value as get_value;
use crate::outer as o;
fn main() -> i64 {
    return get_value() + o::twice() + root_helper();
}",
        )
        .expect("nested modules and aliases check");
        analyze_source(
            "\
mod a {
    pub fn sibling() -> i64 { return 4; }
    pub mod b {
        pub mod c {
            pub fn value() -> i64 { return super::super::sibling(); }
        }
    }
}
fn main() -> i64 { return a::b::c::value(); }",
        )
        .expect("super chains check");
    }

    #[test]
    fn resolves_types_and_variants_across_modules() {
        analyze_source(
            "\
mod model {
    pub struct Point { pub x: i64, pub y: i64 }
    pub enum Status { Idle, Busy(i64) }
}
use model::Point;
use model::Status;
fn main() -> i64 {
    let point = Point { x: 1, y: 2 };
    let status = Status::Busy(point.x + point.y);
    return match status {
        Status::Busy(v) => v,
        Status::Idle => 0,
    };
}",
        )
        .expect("imported struct and enum types check");
        analyze_source(
            "\
mod model {
    pub struct Point { pub x: i64, pub y: i64 }
    pub enum Status { Idle, Busy(i64) }
    pub fn make() -> Point { return Point { x: 2, y: 3 }; }
}
mod user {
    use crate::model::Point;
    pub fn value(point: Point) -> i64 { return point.x + point.y; }
    pub fn build() -> Point { return Point { x: 4, y: 5 }; }
}
fn main() -> i64 {
    let point: model::Point = model::make();
    let status = model::Status::Busy(point.x);
    let status_value = match status {
        model::Status::Busy(v) => v,
        model::Status::Idle => 0,
    };
    return user::value(point) + user::value(user::build()) + status_value;
}",
        )
        .expect("qualified type paths and imported nested types check");
        analyze_source(
            "\
mod geometry {
    pub struct Point { pub x: i64, pub y: i64 }
}
mod drawing {
    use crate::geometry::Point;
    pub struct Line { pub start: Point, pub end: Point }
    pub fn span(line: Line) -> i64 { return line.end.x - line.start.x; }
}
fn main() -> i64 {
    let line = drawing::Line {
        start: geometry::Point { x: 1, y: 2 },
        end: geometry::Point { x: 5, y: 6 },
    };
    return drawing::span(line);
}",
        )
        .expect("module-qualified struct field types check");
    }

    #[test]
    fn module_items_work_in_constant_evaluation_and_statics() {
        analyze_source(
            "\
mod constants {
    pub const LIMIT: i64 = 4;
}
const DOUBLE: i64 = crate::constants::LIMIT * 2;
fn main() -> i64 {
    return constants::LIMIT + DOUBLE;
}",
        )
        .expect("module item paths in const expressions check");
        analyze_source(
            "\
mod state {
    pub static mut COUNTER: i64 = 0;
}
fn main() {
    state::COUNTER = state::COUNTER + 1;
}",
        )
        .expect("module static mut assignment checks");
    }

    #[test]
    fn enforces_module_privacy() {
        analyze_source(
            "\
fn helper() -> i64 { return 5; }
mod alpha {
    pub fn call() -> i64 { return crate::helper() + super::helper(); }
}
fn main() -> i64 { return alpha::call(); }",
        )
        .expect("root private items are visible to descendant modules via paths");
        assert!(
            error(
                "mod alpha { fn secret() -> i64 { return 1; } pub fn open() -> i64 { return 2; } } mod beta { pub fn peek() -> i64 { return crate::alpha::secret(); } } fn main() {}"
            )
            .message
            .contains("function `alpha::secret` is private")
        );
        assert!(
            error(
                "mod alpha { struct Hidden { x: i64 } } mod beta { fn f() -> i64 { let h = crate::alpha::Hidden { x: 1 }; return h.x; } } fn main() {}"
            )
            .message
            .contains("struct `alpha::Hidden` is private")
        );
        assert!(
            error(
                "mod alpha { mod inner { pub fn f() -> i64 { return 1; } } } mod beta { fn g() -> i64 { return crate::alpha::inner::f(); } } fn main() {}"
            )
            .message
            .contains("module `alpha::inner` is private")
        );
        analyze_source(
            "\
mod alpha {
    pub mod inner {
        pub fn f() -> i64 { return 1; }
    }
}
mod beta {
    pub fn g() -> i64 { return crate::alpha::inner::f(); }
}
fn main() -> i64 { return beta::g(); }",
        )
        .expect("public modules are accessible from sibling modules");
    }

    #[test]
    fn enforces_struct_field_privacy() {
        analyze_source(
            "\
mod shapes {
    pub struct Point { pub x: i64, hidden: i64 }
    pub mod detail {
        use super::Point;
        pub fn make() -> Point { return Point { x: 4, hidden: 5 }; }
    }
    pub fn make() -> Point { return Point { x: 1, hidden: 2 }; }
    pub fn sum(point: Point) -> i64 { return point.x + point.hidden; }
}
use shapes::Point;
fn main() -> i64 {
    let point = shapes::make();
    let x = point.x;
    let copy: Point = point;
    let other = shapes::detail::make();
    return x + shapes::sum(copy) + shapes::sum(other);
}",
        )
        .expect("private fields are accessible in the declaring module and its descendants");
        assert!(
            error(
                "mod shapes { pub struct Point { pub x: i64, hidden: i64 } pub fn make() -> Point { return Point { x: 1, hidden: 2 }; } } fn main() { let p = shapes::make(); let v = p.hidden; }"
            )
            .message
            .contains("field `hidden` of struct `shapes::Point` is private")
        );
        assert!(
            error(
                "mod shapes { pub struct Point { x: i64 } } fn main() { let p = shapes::Point { x: 1 }; }"
            )
            .message
            .contains("field `x` of struct `shapes::Point` is private")
        );
        assert!(
            error(
                "mod shapes { pub struct Point { pub x: i64, hidden: i64 } pub fn make() -> Point { return Point { x: 1, hidden: 2 }; } } fn main() { let p = shapes::make(); let v = match p { shapes::Point { hidden } => hidden }; }"
            )
            .message
            .contains("field `hidden` of struct `shapes::Point` is private")
        );
    }

    #[test]
    fn rejects_invalid_module_declarations_and_imports() {
        assert!(error("mod a { fn f() {} fn f() {} } fn main() {}")
            .message
            .contains("function `f` is defined more than once"));
        assert!(
            error("mod a { pub fn f() {} } mod a { pub fn g() {} } fn main() {}")
                .message
                .contains("module `a` is defined more than once")
        );
        assert!(
            error("mod a { pub struct P { x: i64 } } struct a { x: i64 } fn main() {}")
                .message
                .contains("defined more than once")
        );
        assert!(error("use missing::thing; fn main() {}")
            .message
            .contains("unresolved import `missing::thing`"));
        assert!(error(
            "mod a { pub fn f() {} pub fn g() {} } use a::f as x; use a::g as x; fn main() {}"
        )
        .message
        .contains("the name `x` is defined multiple times in this scope"));
        assert!(
            error("mod a { fn secret() {} } use a::secret; fn main() {}")
                .message
                .contains("function `a::secret` is private")
        );
        assert!(error("enum E { A } use E::A; fn main() {}")
            .message
            .contains("importing enum variants is not supported"));
        assert!(
            error("mod a { pub fn f() {} } use a::f; fn f() {} fn main() {}")
                .message
                .contains("defined multiple times")
        );
        assert!(
            error("mod a { pub const X: i64 = 1; } mod b { pub fn f() -> i64 { return crate::a::Y; } } fn main() {}")
                .message
                .contains("unresolved path `crate::a::Y`")
        );
    }

    #[test]
    fn root_main_is_required_and_nested_main_is_not_entry() {
        let diagnostic = error("mod a { pub fn main() {} }");
        assert!(diagnostic.message.contains("no entry point"));
        analyze_source("mod a { pub fn main() {} } fn main() {}").expect("root main exists");
    }

    #[test]
    fn validates_module_names_and_cross_module_payload_types() {
        assert!(error("mod i64 { } fn main() {}")
            .message
            .contains("conflicts with a built-in type"));
        assert!(error("mod crate { } fn main() {}")
            .message
            .contains("is reserved"));
        assert!(error("mod a { } struct a { x: i64 } fn main() {}")
            .message
            .contains("defined more than once"));
        analyze_source(
            "\
mod model {
    pub struct Point { pub x: i64, pub y: i64 }
    pub enum Shape { Dot(Point), Empty }
}
fn main() -> i64 {
    let shape = model::Shape::Dot(model::Point { x: 1, y: 2 });
    return match shape {
        model::Shape::Dot(point) => point.x + point.y,
        model::Shape::Empty => 0,
    };
}",
        )
        .expect("enum payload referencing a module-local struct resolves");
    }

    #[test]
    fn checks_generic_functions() {
        let analysis = analyze_source(
            "\
struct Pair<A, B> { first: A, second: B }
fn identity<T>(value: T) -> T { return value; }
fn pair<A, B>(a: A, b: B) -> Pair<A, B> { return Pair { first: a, second: b }; }
fn main() -> i64 {
    let number = identity(7);
    let flag = identity(true);
    let text = identity(\"hi\");
    let p = pair(1, true);
    return number;
}",
        )
        .expect("generic functions check");
        assert!(analysis.signatures.contains_key("identity<i64>"));
        assert!(analysis.signatures.contains_key("identity<bool>"));
        assert!(analysis.signatures.contains_key("identity<str>"));
        assert!(analysis.signatures.contains_key("pair<i64, bool>"));
    }

    #[test]
    fn checks_generic_recursion_slices_and_reference_params() {
        analyze_source(
            "\
fn first<T>(values: &[T]) -> T { return values[0]; }
fn set<T>(place: &mut T, value: T) { *place = value; }
fn countdown<T>(value: T, steps: i64) -> T {
    if steps <= 0 { return value; }
    return countdown(value, steps - 1);
}
fn main() -> i64 {
    let values = [3, 4, 5];
    let f = first(&values);
    let mut target = 1;
    set(&mut target, 9);
    let done = countdown(7, 2);
    return f + target + done;
}",
        )
        .expect("generic slices, &mut params, and recursion check");
    }

    #[test]
    fn checks_generic_structs_and_enums() {
        let analysis = analyze_source(
            "\
pub struct Pair<T, U> { pub first: T, pub second: U }
enum Maybe<T> { Nothing, Just(T) }
fn make<T>(value: T) -> Maybe<T> { return Maybe::Just(value); }
fn unwrap_or<T>(value: Maybe<T>, fallback: T) -> T {
    return match value {
        Maybe::Just(inner) => inner,
        Maybe::Nothing => fallback,
    };
}
fn main() -> i64 {
    let inferred = Pair { first: 1, second: true };
    let annotated: Pair<u8, i64> = Pair { first: 250, second: -5 };
    let nested: Pair<Pair<i64, i64>, bool> = Pair { first: Pair { first: 1, second: 2 }, second: true };
    let maybe = make(5);
    let nothing: Maybe<i64> = Maybe::Nothing;
    let a = unwrap_or(maybe, 0);
    let b = unwrap_or(nothing, -1);
    let first = inferred.first;
    return first + a + b;
}",
        )
        .expect("generic structs and enums check");
        assert!(analysis.signatures.contains_key("make<i64>"));
        assert!(analysis.signatures.contains_key("unwrap_or<i64>"));
        assert!(analysis
            .structs
            .iter()
            .any(|layout| layout.name == "Pair<i64, bool>"));
        assert!(analysis
            .enums
            .iter()
            .any(|layout| layout.name == "Maybe<i64>"));
    }

    #[test]
    fn checks_generics_across_modules_and_privacy() {
        analyze_source(
            "\
mod model {
    pub struct Pair<T, U> { pub first: T, pub second: U }
    pub fn identity<T>(value: T) -> T { return value; }
    pub enum Maybe<T> { Nothing, Just(T) }
}
use model::Pair;
use model::identity as id;
use model::Maybe;
fn main() -> i64 {
    let p: Pair<i64, bool> = Pair { first: 1, second: true };
    let m: Maybe<i64> = Maybe::Just(id(5));
    let v = match m { Maybe::Just(value) => value, Maybe::Nothing => 0 };
    return p.first + v;
}",
        )
        .expect("cross-module generics check");
        assert!(
            error("mod model { struct Pair<T> { value: T } } fn main() { let p: model::Pair<i64> = model::Pair { value: 1 }; }")
                .message
                .contains("is private")
        );
        assert!(
            error("mod model { fn identity<T>(value: T) -> T { return value; } } fn main() { let x = model::identity(1); }")
                .message
                .contains("is private")
        );
    }

    #[test]
    fn rejects_invalid_generics() {
        assert!(
            error("struct Pair<T, U> { first: T, second: U } fn main() { let p: Pair = Pair { first: 1, second: 2 }; }")
                .message
                .contains("requires 2 type argument(s)")
        );
        assert!(
            error("struct Pair<T, U> { first: T, second: U } fn main() { let p: Pair<i64> = Pair { first: 1, second: 2 }; }")
                .message
                .contains("expects 2 type argument(s) but 1 were supplied")
        );
        assert!(
            error("struct Point { x: i64 } fn main() { let p: Point<i64> = Point { x: 1 }; }")
                .message
                .contains("does not take type arguments")
        );
        assert!(error(
            "struct Pair<T> { value: T } fn main() { let p: Pair<Missing> = Pair { value: 1 }; }"
        )
        .message
        .contains("unknown type `Missing`"));
        assert!(
            error("struct Node<T> { next: Node<T> } fn take(node: Node<i64>) {} fn main() {}")
                .message
                .contains("recursive type")
        );
        assert!(
            error("struct Same<T> { first: T, second: T } fn main() { let a: u8 = 1; let s = Same { first: a, second: true }; }")
                .message
                .contains("expected `u8`, found `bool`")
        );
        assert!(
            error("struct Same<T> { first: T, second: T } fn main() { let s = Same { first: 1, second: true }; }")
                .message
                .contains("expected `bool`, found `i64`")
        );
        assert!(
            error("struct Pair<A, B> { first: A, second: B } fn same_pair<T>(pair: Pair<T, T>) {} fn main() { let p: Pair<u8, bool> = Pair { first: 1, second: true }; same_pair(p); }")
                .message
                .contains("type mismatch for type parameter `T`")
        );
        assert!(
            error("struct Many<T> { a: T, b: T, c: T, d: T, e: T, f: T, g: T } fn take(m: Many<i64>) {} fn main() {}")
                .message
                .contains("occupies 7 words")
        );
        assert!(
            error("enum Maybe<T> { Nothing, Just(T) } fn main() { let x = Maybe::Nothing; }")
                .message
                .contains("cannot infer type parameter `T`")
        );
        // A generic identity instantiated at a reference type returns a
        // reference whose region binds to the argument's at the call site.
        analyze_source(
            "fn identity<T>(value: T) -> T { return value; } fn main() { let x = 1; let r = identity(&x); let v = *r; }",
        )
        .expect("identity over a reference checks");
        assert!(
            error("fn identity<T>(value: T) -> T { return value; } fn main() { let mut x = 1; let r = identity(&x); x = 2; let v = *r; }")
                .message
                .contains("cannot assign to `x`")
        );
        assert!(error(
            "fn identity<T>(value: T) -> T { return value; } fn main() { let f = identity; }"
        )
        .message
        .contains("cannot be used as a value"));
        assert!(
            error("fn make<T>() -> T { __exit(1); } fn main() { let x = make(); }")
                .message
                .contains("cannot infer type parameter `T`")
        );
        analyze_source("fn make<T>() -> T { __exit(1); } fn main() { let x: u8 = make(); }")
            .expect("expected return type can drive type-parameter inference");
        analyze_source("fn identity<T>(value: T) -> T { return value; } fn main() { let x: u8 = identity(1); }")
            .expect("expected return type can drive literal inference");
        assert!(
            error("fn many<A, B, C, D, E, F, G>(a: A, b: B, c: C, d: D, e: E, f: F, g: G) {} fn main() { many(1, 2, 3, 4, 5, 6, 7); }")
                .message
                .contains("argument words")
        );
    }

    #[test]
    fn checks_traits_methods_and_bounds() {
        analyze_source(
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
    fn bump(&mut self) { (*self).x = (*self).x + 1; }
}
impl Point {
    fn product(self) -> i64 { return self.x * self.y; }
}
fn describe<T: Score>(value: T) -> i64 { return value.score(); }
fn add_value<T: Score>(value: T, delta: i64) -> i64 { return value.add(delta); }
fn bump_value<T: Score>(value: &mut T) { value.bump(); }
fn main() -> i64 {
    let mut point = Point { x: 2, y: 3 };
    let a = describe(point);
    let b = add_value(point, 1);
    let c = point.product();
    bump_value(&mut point);
    let reference = &point;
    let d = reference.add(1);
    let mutable = &mut point;
    mutable.bump();
    return a + b + c + d + point.x;
}",
        )
        .expect("traits, bounds, and methods check");
        analyze_source(
            "\
mod scoring {
    pub trait Score { fn score(self) -> i64; }
    pub struct Item { pub value: i64 }
    impl Score for Item { fn score(self) -> i64 { return self.value; } }
}
use scoring::Score;
use scoring::Item;
fn total<T: Score>(value: T) -> i64 { return value.score(); }
fn main() { let item = Item { value: 4 }; let v = total(item); }",
        )
        .expect("module trait import and bound check");
        analyze_source(
            "\
trait Marker { }
struct Point { x: i64 }
impl Marker for Point { }
fn require<T: Marker>(value: T) { }
fn main() { require(Point { x: 1 }); }",
        )
        .expect("empty marker trait bound checks");
        analyze_source(
            "\
trait A { fn a(self) -> i64; }
trait B { fn b(self) -> i64; }
struct S { x: i64 }
impl A for S { fn a(self) -> i64 { return self.x; } }
impl B for S { fn b(self) -> i64 { return self.x + 1; } }
fn both<T: A + B>(value: T) -> i64 { return value.a() + value.b(); }
fn main() { let s = S { x: 1 }; let v = both(s); }",
        )
        .expect("multiple bounds check");
    }

    #[test]
    fn rejects_invalid_traits_and_impls() {
        assert!(
            error("trait T { fn a(self) -> i64; fn b(self) -> i64; } struct S { x: i64 } impl T for S { fn a(self) -> i64 { return self.x; } } fn main() {}")
                .message
                .contains("missing method `b`")
        );
        assert!(
            error("trait T { fn a(self) -> i64; } struct S { x: i64 } impl T for S { fn a(self) -> i64 { return self.x; } fn b(self) -> i64 { return 0; } } fn main() {}")
                .message
                .contains("not declared in trait")
        );
        assert!(
            error("trait T { fn a(&self) -> i64; } struct S { x: i64 } impl T for S { fn a(self) -> i64 { return self.x; } } fn main() {}")
                .message
                .contains("receiver does not match")
        );
        assert!(
            error("trait T { fn a(&self, x: i64) -> i64; } struct S { x: i64 } impl T for S { fn a(&self, x: bool) -> i64 { return 0; } } fn main() {}")
                .message
                .contains("parameter 1 does not match")
        );
        assert!(
            error("trait T { fn a(self) -> i64; } struct S { x: i64 } impl T for S { fn a(self) -> bool { return true; } } fn main() {}")
                .message
                .contains("return type does not match")
        );
        assert!(
            error("trait T { fn a(self) -> i64; } struct S { x: i64 } impl T for S { fn a(self) -> i64 { return 1; } } impl T for S { fn a(self) -> i64 { return 2; } } fn main() {}")
                .message
                .contains("duplicate implementation")
        );
        assert!(
            error("trait T { fn a(self) -> i64; } struct S { x: i64 } impl T for S { fn a(self) -> i64 { return 1; } fn a(self) -> i64 { return 2; } } fn main() {}")
                .message
                .contains("defined more than once in this impl block")
        );
        assert!(
            error("struct S { x: i64 } impl Missing for S { fn a(self) -> i64 { return 1; } } fn main() {}")
                .message
                .contains("unknown trait `Missing`")
        );
        assert!(error(
            "struct S { x: i64 } fn main() { let s = S { x: 1 }; let v = s.missing(); }"
        )
        .message
        .contains("no method named `missing` found for type `S`"));
        assert!(
            error("trait Score { fn score(self) -> i64; } fn need<T: Score>(value: T) -> i64 { return value.score(); } fn main() { let x = 1; let v = need(x); }")
                .message
                .contains("type `i64` does not implement trait `Score`")
        );
        assert!(
            error("trait T { fn bump(&mut self); } struct S { x: i64 } impl T for S { fn bump(&mut self) { (*self).x = 1; } } fn main() { let s = S { x: 1 }; let r = &s; r.bump(); }")
                .message
                .contains("cannot call a `&mut self` method through an immutable reference")
        );
        assert!(
            error("trait T { fn bump(&mut self); } struct S { x: i64 } impl T for S { fn bump(&mut self) { (*self).x = 1; } } fn main() { let s = S { x: 1 }; s.bump(); }")
                .message
                .contains("immutable variable `s`")
        );
        assert!(
            error("trait A { fn f(self) -> i64; } trait B { fn f(self) -> i64; } struct S { x: i64 } impl A for S { fn f(self) -> i64 { return 1; } } impl B for S { fn f(self) -> i64 { return 2; } } fn main() { let s = S { x: 1 }; let v = s.f(); }")
                .message
                .contains("multiple trait implementations define method `f`")
        );
        assert!(error("fn need<T: Missing>(value: T) {} fn main() {}")
            .message
            .contains("unknown trait `Missing`"));
    }

    #[test]
    fn checks_format_intrinsic() {
        analyze_source(
            "\
fn main() {
    let narrow: i8 = -1;
    let text = \"ok\";
    __format(1, \"value={} hex={:x} upper={:X} bin={:b} oct={:o} bool={} text={} braces={{}}\\n\", -42, 255, 255, 5, 8, true, text);
    __format(2, \"no args\");
    __format(1, \"{}\", narrow);
}",
        )
        .expect("valid __format calls check");
    }

    #[test]
    fn rejects_invalid_format_calls() {
        assert!(error("fn main() { __format(1); }")
            .message
            .contains("needs at least 2 arguments"));
        assert!(error("fn main() { let f = \"x\"; __format(1, f); }")
            .message
            .contains("must be a string literal"));
        assert!(error("fn main() { __format(1, \"{}\", 1, 2); }")
            .message
            .contains("format string expects 1 argument(s) but 2 were supplied"));
        assert!(error("fn main() { __format(1, \"{} {}\", 1); }")
            .message
            .contains("expects 2 argument(s) but 1"));
        assert!(error("fn main() { __format(1, \"{:08}\", 1); }")
            .message
            .contains("unsupported format specifier"));
        assert!(error("fn main() { __format(1, \"open {\", 1); }")
            .message
            .contains("unterminated"));
        assert!(error("fn main() { __format(1, \"close }\", 1); }")
            .message
            .contains("unmatched"));
        assert!(error(
            "struct P { x: i64 } fn main() { let p = P { x: 1 }; __format(1, \"{}\", p); }"
        )
        .message
        .contains("cannot format value of type `P` with `{}`"));
        assert!(error("fn main() { __format(1, \"{:x}\", true); }")
            .message
            .contains("`{:x}` requires an integer argument, found `bool`"));
        assert!(error("fn main() { __format(1, \"{:b}\", \"x\"); }")
            .message
            .contains("`{:b}` requires an integer argument, found `str`"));
        assert!(error("fn __format(a: i64) {} fn main() {}")
            .message
            .contains("cannot be redefined"));
    }

    #[test]
    fn checks_self_default_methods_and_associated_functions() {
        analyze_source(
            "\
trait Factory {
    fn create(value: i64) -> Self;
    fn zero() -> Self;
    fn value(&self) -> i64;
    fn doubled(&self) -> i64 {
        return self.value() * 2;
    }
    fn copy(&self) -> Self;
    fn copy_twice(&self) -> Self {
        let first: Self = self.copy();
        return first.copy();
    }
}
struct Point { x: i64, y: i64 }
impl Factory for Point {
    fn create(value: i64) -> Self { return Self { x: value, y: value + 1 }; }
    fn zero() -> Self { return Self { x: 0, y: 0 }; }
    fn value(&self) -> i64 { return self.x + self.y; }
    fn copy(&self) -> Self { return Self { x: self.x, y: self.y }; }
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
    let copy = p.copy_twice();
    if p.doubled() != 10 { return 1; }
    if z.value() != 0 { return 2; }
    if q.sum() != 7 { return 3; }
    return copy.value();
}",
        )
        .expect("Self, default methods, and associated functions check");
        analyze_source(
            "\
trait Describe {
    fn value(self) -> i64;
    fn label(self) -> i64 { return self.value() + 1; }
}
struct S { x: i64 }
impl Describe for S {
    fn value(self) -> i64 { return self.x; }
    fn label(self) -> i64 { return self.value() * 10; }
}
fn main() { let s = S { x: 4 }; let v = s.label(); }",
        )
        .expect("overriding a default method checks");
    }

    #[test]
    fn rejects_invalid_associated_functions_and_self() {
        assert!(error(
            "trait T { fn a() -> Self; } struct S { x: i64 } impl T for S { } fn main() {}"
        )
        .message
        .contains("missing method `a`"));
        assert!(
            error("trait T { fn a() -> Self; } struct S { x: i64 } impl T for S { fn a(x: i64) -> Self { return S { x }; } } fn main() {}")
                .message
                .contains("has 0 parameter(s)")
        );
        assert!(
            error("trait T { fn a(&self) -> i64; } struct S { x: i64 } impl T for S { fn a(self) -> i64 { return self.x; } } fn main() {}")
                .message
                .contains("receiver does not match")
        );
        assert!(
            error("trait T { fn a(self) -> Self; } struct S { x: i64 } impl T for S { fn a(self) -> i64 { return self.x; } } fn main() {}")
                .message
                .contains("return type does not match")
        );
        assert!(
            error("trait T { fn make() -> Self; } struct S { x: i64 } impl T for S { fn make() -> Self { return S { x: 1 }; } } fn main() { let s = S { x: 1 }; let v = s.make(); }")
                .message
                .contains("no method named `make` found for type `S`")
        );
        assert!(
            error("trait T { fn value(&self) -> i64; } struct S { x: i64 } impl T for S { fn value(&self) -> i64 { return self.x; } } fn main() { let s = S { x: 1 }; let v = S::value(); }")
                .message
                .contains("no associated function `value` found for type `S`")
        );
        assert!(error("fn f(value: Self) {} fn main() {}")
            .message
            .contains("unknown type `Self`"));
        assert!(
            error("trait T { fn bump(&mut self); } struct S { x: i64 } impl T for S { fn bump(&mut self) { (*self).x = 1; } } fn main() { let mut s = S { x: 1 }; let r = &s; r.bump(); }")
                .message
                .contains("cannot call a `&mut self` method through an immutable reference")
        );
    }

    #[test]
    fn checks_generic_inherent_impls() {
        analyze_source(
            "\
struct Pair<T, U> { pub first: T, pub second: U }
impl<T, U> Pair<T, U> {
    fn first(self) -> T { return self.first; }
    fn second(&self) -> U { return self.second; }
    fn make(first: T, second: U) -> Self { return Self { first, second }; }
    fn swap(self) -> Pair<U, T> { return Pair { first: self.second, second: self.first }; }
}
fn main() -> i64 {
    let pair: Pair<i64, bool> = Pair::make(1, true);
    let first = pair.first();
    let second = pair.second();
    let swapped = pair.swap();
    if second {
        return first + swapped.first as i64 + swapped.second;
    }
    return 0;
}",
        )
        .expect("generic inherent impls check");
    }

    #[test]
    fn checks_generic_trait_impls() {
        analyze_source(
            "\
trait Score {
    fn score(self) -> i64;
    fn bonus(self) -> i64 { return self.score() + 1; }
}
struct N { pub value: i64 }
impl Score for N {
    fn score(self) -> i64 { return self.value; }
}
struct Pair<T> { pub first: T, pub second: T }
impl<T: Score> Pair<T> {
    fn total(self) -> i64 { return self.first.score() + self.second.score(); }
}
impl<T: Score> Score for Pair<T> {
    fn score(self) -> i64 { return self.first.score() + self.second.score(); }
}
fn total<T: Score>(value: T) -> i64 { return value.score(); }
fn main() -> i64 {
    let pair: Pair<N> = Pair { first: N { value: 1 }, second: N { value: 2 } };
    let a = pair.total();
    let b = pair.score();
    let c = pair.bonus();
    let d = total(pair);
    return a + b + c + d;
}",
        )
        .expect("generic trait impls and bounds check");
    }

    #[test]
    fn rejects_invalid_generic_impls() {
        assert!(
            error("impl<T> T { fn f(self) -> i64 { return 0; } } fn main() {}")
                .message
                .contains("cannot be a bare type parameter")
        );
        assert!(
            error("struct Pair<T> { x: T } impl<T: Missing> Pair<T> { fn f(self) -> i64 { return 0; } } fn main() {}")
                .message
                .contains("unknown trait `Missing`")
        );
        assert!(
            error("trait Score { fn score(self) -> i64; } struct Pair<T> { x: T } impl<T> Score for Pair<T> { } fn main() {}")
                .message
                .contains("missing method `score`")
        );
        assert!(
            error("trait Score { fn score(self) -> i64; } struct Pair<T> { x: T } impl<T> Score for Pair<T> { fn score(self) -> i64 { return 0; } fn extra(self) {} } fn main() {}")
                .message
                .contains("not declared in trait")
        );
        assert!(
            error("struct Pair<T, U> { first: T, second: U } impl<T, U> Pair<T, U> { fn make(first: T, second: U) -> Self { return Self { first, second }; } } fn main() { let p = Pair::make(1, true); }")
                .message
                .contains("cannot infer type arguments for associated function `Pair::make`")
        );
        assert!(
            error("trait Score { fn score(self) -> i64; } struct N { x: i64 } struct Pair<T> { first: T } impl<T: Score> Pair<T> { fn total(self) -> i64 { return self.first.score(); } } fn main() { let p = Pair { first: N { x: 1 } }; let v = p.total(); }")
                .message
                .contains("no method named `total` found for type `Pair<N>`")
        );
        assert!(
            error("trait Score { fn score(self) -> i64; } struct N { x: i64 } struct Pair<T> { first: T } impl<T: Score> Score for Pair<T> { fn score(self) -> i64 { return self.first.score(); } } fn total<T: Score>(value: T) -> i64 { return value.score(); } fn main() { let p = Pair { first: N { x: 1 } }; let v = total(p); }")
                .message
                .contains("type `Pair<N>` does not implement trait `Score`")
        );
        assert!(
            error("trait Score { fn score(self) -> i64; } struct Pair<T> { first: T } impl<T> Score for Pair<T> { fn score(self) -> bool { return true; } } fn main() { let p = Pair { first: 1 }; let v = p.score(); }")
                .message
                .contains("return type does not match")
        );
    }

    #[test]
    fn checks_dyn_traits() {
        analyze_source(
            "\
trait Value {
    fn value(&self) -> i64;
    fn scaled(&self, factor: i64) -> i64;
}
struct Point { pub x: i64, pub y: i64 }
impl Value for Point {
    fn value(&self) -> i64 { return self.x + self.y; }
    fn scaled(&self, factor: i64) -> i64 { return (self.x + self.y) * factor; }
}
struct Other { pub n: i64 }
impl Value for Other {
    fn value(&self) -> i64 { return self.n * 10; }
    fn scaled(&self, factor: i64) -> i64 { return self.n * factor; }
}
trait Counter {
    fn bump(&mut self);
    fn current(&self) -> i64;
}
struct Count { pub value: i64 }
impl Counter for Count {
    fn bump(&mut self) { self.value = self.value + 1; }
    fn current(&self) -> i64 { return self.value; }
}
fn read(value: &dyn Value) -> i64 { return value.value(); }
fn scale(value: &dyn Value, factor: i64) -> i64 { return value.scaled(factor); }
fn bump(counter: &mut dyn Counter) { counter.bump(); }
fn main() -> i64 {
    let point = Point { x: 1, y: 2 };
    let other = Other { n: 4 };
    let mut object: &dyn Value = &point;
    let a = read(object);
    let b = read(&other);
    let c = scale(&point, 3);
    object = &other;
    let mut count = Count { value: 10 };
    let counter: &mut dyn Counter = &mut count;
    bump(counter);
    counter.bump();
    let d = counter.current();
    return a + b + c + d;
}",
        )
        .expect("trait objects check");
        // `&T` to `&dyn Trait` coercion applies at `let`, `return`, and
        // assignment positions for already-checked reference values, keeping
        // the borrow's region so lifetime binding still works.
        analyze_source(
            "\
trait T { fn f(&self); }
struct N { x: i64 }
impl T for N { fn f(&self) {} }
fn main() {
    let n = N { x: 1 };
    let r = &n;
    let o: &dyn T = r;
    o.f();
}",
        )
        .expect("let-position dyn coercion of a reference value");
        analyze_source(
            "\
trait T { fn f(&self); }
struct N { x: i64 }
impl T for N { fn f(&self) {} }
fn wrap<'a>(n: &'a N) -> &'a dyn T { let r = n; return r; }
fn main() { let n = N { x: 1 }; let o = wrap(&n); o.f(); }",
        )
        .expect("return-position dyn coercion preserves the parameter region");
        analyze_source(
            "\
trait T { fn f(&self); }
struct N { x: i64 }
impl T for N { fn f(&self) {} }
fn main() {
    let n = N { x: 1 };
    let mut o: &dyn T = &n;
    let r = &n;
    o = r;
    o.f();
}",
        )
        .expect("assignment-position dyn coercion checks");
        // `&array` to `&[T]` unsizing also applies at `let` for a stored
        // reference value.
        analyze_source(
            "fn main() { let a = [1, 2, 3]; let r = &a; let s: &[i64] = r; let v = s[0]; }",
        )
        .expect("let-position slice coercion of a reference value");
        // A failed trait bound reports the coercion diagnostic.
        assert!(
            error("trait T { fn f(&self); } struct N { x: i64 } fn main() { let n = N { x: 1 }; let r = &n; let o: &dyn T = r; }")
                .message
                .contains("does not implement trait `T`")
        );
    }

    #[test]
    fn checks_dyn_traits_with_generic_impl_and_defaults() {
        analyze_source(
            "\
trait Value {
    fn value(&self) -> i64;
    fn doubled(&self) -> i64 { return self.value() * 2; }
}
struct N { pub n: i64 }
impl Value for N {
    fn value(&self) -> i64 { return self.n; }
}
struct Holder<T> { pub value: T }
impl<T: Value> Value for Holder<T> {
    fn value(&self) -> i64 { return self.value.value(); }
}
fn read(value: &dyn Value) -> i64 { return value.doubled(); }
fn main() -> i64 {
    let holder = Holder { value: N { n: 5 } };
    let object: &dyn Value = &holder;
    return read(object);
}",
        )
        .expect("generic trait impl in a vtable checks");
    }

    #[test]
    fn rejects_invalid_dyn_traits() {
        assert!(
            error("trait T { fn f(self); } fn f(value: &dyn T) {} fn main() {}")
                .message
                .contains("not object-safe: method `f` takes `self` by value")
        );
        assert!(
            error("trait T { fn make() -> i64; } fn f(value: &dyn T) {} fn main() {}")
                .message
                .contains("associated function `make` has no receiver")
        );
        assert!(
            error("trait T { fn compare(&self, other: &Self) -> bool; } fn f(value: &dyn T) {} fn main() {}")
                .message
                .contains("uses `Self` in its parameters or return type")
        );
        assert!(error("fn f(value: &dyn Missing) {} fn main() {}")
            .message
            .contains("unknown trait `Missing`"));
        assert!(
            error("trait Value { fn value(&self) -> i64; } struct N { x: i64 } fn f(v: &dyn Value) {} fn main() { let n = N { x: 1 }; f(&n); }")
                .message
                .contains("type `N` does not implement trait `Value`")
        );
        assert!(
            error("trait Value { fn value(&self) -> i64; } struct N { x: i64 } impl Value for N { fn value(&self) -> i64 { return self.x; } } fn main() { let n = N { x: 1 }; let o: &dyn Value = &n; let v = o.missing(); }")
                .message
                .contains("no method named `missing` found for trait object `Value`")
        );
        assert!(
            error("trait C { fn bump(&mut self); } struct N { x: i64 } impl C for N { fn bump(&mut self) { self.x = 1; } } fn main() { let n = N { x: 1 }; let o: &dyn C = &n; o.bump(); }")
                .message
                .contains("cannot call a `&mut self` method through a shared `&dyn C`")
        );
        // `-> &dyn T` with no input lifetime cannot be elided.
        assert!(
            error("trait T { fn f(&self); } fn make() -> &dyn T { __exit(1); } fn main() {}")
                .message
                .contains("missing lifetime specifier")
        );
        assert!(
            error("trait T { fn f(&self); } struct N { x: i64 } impl T for N { fn f(&self) {} } fn main() { let n = N { x: 1 }; let o: &dyn T = &n; let v = match o { _ => 1 }; }")
                .message
                .contains("cannot match on values of type `&dyn T`")
        );
    }

    #[test]
    fn rejects_writes_while_shared_borrow_is_live() {
        let diagnostic = error("fn main() { let mut x = 1; let r = &x; x = 2; let v = *r; }");
        assert!(diagnostic.message.contains("cannot assign to `x`"));
    }

    #[test]
    fn rejects_reads_while_mutable_borrow_is_live() {
        let diagnostic =
            error("fn main() { let mut x = 1; let r = &mut x; let v = x + 1; *r = 2; }");
        assert!(diagnostic.message.contains("cannot use `x`"));
    }

    #[test]
    fn rejects_conflicting_borrows_in_one_statement() {
        let diagnostic = error(
            "fn pair(a: &i64, b: &mut i64) {} fn main() { let mut x = 1; pair(&x, &mut x); }",
        );
        assert!(diagnostic
            .message
            .contains("cannot borrow `x` as mutable because it is also borrowed"));
        // The `&mut x` operand read trips the use-check before the
        // borrow-creation check runs.
        let diagnostic =
            error("fn main() { let mut x = 1; let a = &mut x; let b = &mut x; *a = 1; *b = 2; }");
        assert!(diagnostic.message.contains("mutably borrowed"));
    }

    #[test]
    fn expires_loans_at_the_holders_last_use() {
        analyze_source("fn main() { let mut x = 1; let r = &mut x; *r = 5; x = 6; }")
            .expect("mutable borrow ends after its last use");
        analyze_source(
            "fn main() { let mut x = 1; let r = &x; let v = *r; x = 2; let w = x + v; }",
        )
        .expect("shared borrow ends after its last use");
    }

    #[test]
    fn expires_loans_for_unused_holders() {
        analyze_source("fn main() { let mut x = 1; let r = &x; x = 2; let v = x; }")
            .expect("an unused borrow does not block later writes");
        analyze_source("fn main() { let mut x = 1; let r = &mut x; x = 2; let v = x; }")
            .expect("an unused mutable borrow does not block later writes");
    }

    #[test]
    fn propagates_loans_through_reference_copies() {
        let diagnostic =
            error("fn main() { let mut x = 1; let r1 = &x; let r2 = r1; x = 2; let v = *r2; }");
        assert!(diagnostic.message.contains("cannot assign to `x`"));
        analyze_source(
            "fn main() { let mut x = 1; let r1 = &x; let r2 = r1; let v = *r2; x = 2; }",
        )
        .expect("the copied borrow also ends at its last use");
    }

    #[test]
    fn tracks_borrows_stored_by_assignment() {
        let diagnostic = error(
            "fn main() { let mut a = 1; let mut b = 2; let mut r: &i64 = &a; r = &b; b = 5; let v = *r; }",
        );
        assert!(diagnostic.message.contains("cannot assign to `b`"));
        analyze_source(
            "fn main() { let mut a = 1; let mut b = 2; let mut r: &i64 = &a; r = &b; let v = *r; b = 5; }",
        )
        .expect("the stored borrow ends after its last use");
    }

    #[test]
    fn statement_loans_do_not_outlive_their_statement() {
        analyze_source(
            "fn take(r: &i64) -> i64 { return *r; } fn main() { let mut x = 1; let a = take(&x); x = 2; let b = take(&x); let v = a + b; }",
        )
        .expect("call-argument borrows end with the statement");
    }

    #[test]
    fn loans_expire_with_their_scope() {
        analyze_source("fn main() { let mut x = 1; if true { let r = &mut x; *r = 1; } x = 2; }")
            .expect("a borrow cannot outlive its binding's scope");
    }

    #[test]
    fn checks_returned_references() {
        analyze_source(
            "fn id(r: &i64) -> &i64 { return r; } fn main() { let x = 1; let r = id(&x); let v = *r; }",
        )
        .expect("parameter-derived reference return checks");
        analyze_source(
            "fn idm(r: &mut i64) -> &mut i64 { return r; } fn main() { let mut x = 1; let r = idm(&mut x); *r = 5; }",
        )
        .expect("mutable parameter-derived reference return checks");
        analyze_source(
            "fn wrap(r: &i64) -> &i64 { return id(r); } fn id(r: &i64) -> &i64 { return r; } fn main() { let x = 1; let r = wrap(&x); let v = *r; }",
        )
        .expect("region propagation through a call checks");
        analyze_source(
            "struct S { x: i64 } fn get(s: &S) -> &i64 { return &s.x; } fn main() { let s = S { x: 1 }; let r = get(&s); let v = *r; }",
        )
        .expect("field borrow through a parameter checks");
        analyze_source(
            "static X: i64 = 5; fn get() -> &'static i64 { return &X; } fn main() { let r = get(); let v = *r; }",
        )
        .expect("static-derived reference return checks");
        analyze_source(
            "struct P { x: i64 } impl P { fn get(&self) -> &i64 { return &self.x; } } fn main() { let p = P { x: 1 }; let r = p.get(); let v = *r; }",
        )
        .expect("method reference return checks");
        analyze_source(
            "fn first<'a, 'b>(a: &'a i64, b: &'b i64) -> &'a i64 { return a; } fn main() { let x = 1; let y = 2; let r = first(&x, &y); let v = *r; }",
        )
        .expect("explicit lifetime parameters check");
        analyze_source(
            "fn pick<'a>(a: &'a i64, b: &'a i64) -> &'a i64 { return a; } fn wrap<'a, 'b>(a: &'a i64, b: &'b i64) -> &'a i64 { return pick(a, a); } fn main() {}",
        )
        .expect("same-region arguments bind one lifetime");
        assert!(
            error("fn f(x: i64) -> &'static i64 { return &x; } fn main() {}")
                .message
                .contains("cannot return a reference to a local variable")
        );
        assert!(error("fn f() -> &'static i64 { return &1; } fn main() {}")
            .message
            .contains("cannot return a reference to a temporary value"));
        // `-> &i64` with no input lifetime is rejected like Rust's E0106.
        assert!(error("fn f() -> &i64 { return &1; } fn main() {}")
            .message
            .contains("missing lifetime specifier"));
        // Two parameters with different lifetimes cannot feed one `'a`.
        assert!(
            error("fn pick<'a>(a: &'a i64, b: &'a i64) -> &'a i64 { return a; } fn wrap<'a, 'b>(a: &'a i64, b: &'b i64) -> &'a i64 { return pick(a, b); } fn main() {}")
                .message
                .contains("incompatible regions")
        );
        // Slice returns elide like references: the single input region is
        // adopted, and a local-derived slice is rejected on return.
        analyze_source("fn f(s: &[i64]) -> &[i64] { return s; } fn main() {}")
            .expect("elided slice return checks");
        analyze_source(
            "fn first<'a>(s: &'a [i64]) -> &'a i64 { return &s[0]; } fn main() { let a = [1, 2]; let r = first(&a); let v = *r; }",
        )
        .expect("explicit-lifetime slice element return checks");
        assert!(
            error("fn f() -> &'static [i64] { let a = [1]; return &a; } fn main() {}")
                .message
                .contains("cannot return a reference to a local variable")
        );
        // Trait-object returns are region-checked like other borrows; the
        // `&*n` reborrow carries the parameter's region through the `&dyn`
        // coercion.
        analyze_source(
            "trait T { fn f(&self); } struct N { x: i64 } impl T for N { fn f(&self) {} } fn wrap<'a>(n: &'a N) -> &'a dyn T { return &*n; } fn main() { let n = N { x: 1 }; let o = wrap(&n); o.f(); }",
        )
        .expect("trait-object return through a parameter checks");
        analyze_source(
            "trait T { fn f(&self); } struct N { x: i64 } impl T for N { fn f(&self) {} } static N: N = N { x: 1 }; fn make() -> &'static dyn T { return &N; } fn main() { let o = make(); o.f(); }",
        )
        .expect("static trait-object return checks");
        assert!(
            error("trait T { fn f(&self); } struct N { x: i64 } impl T for N { fn f(&self) {} } fn make() -> &'static dyn T { let n = N { x: 1 }; return &n; } fn main() {}")
                .message
                .contains("cannot return a reference to a local variable")
        );
    }

    #[test]
    fn checks_method_lifetime_parameters() {
        // Inherent method with an explicit lifetime parameter.
        analyze_source(
            "struct S { x: i64 } impl S { fn pick<'a>(&self, a: &'a i64, b: &'a i64) -> &'a i64 { return a; } } fn main() { let s = S { x: 1 }; let x = 2; let y = 3; let r = s.pick(&x, &y); let v = *r; }",
        )
        .expect("inherent method lifetime parameters check");
        // Trait and impl may name the lifetime differently; the region
        // structure must still match.
        analyze_source(
            "trait Get { fn get<'a>(&self, other: &'a i64) -> &'a i64; } struct N { x: i64 } impl Get for N { fn get<'b>(&self, other: &'b i64) -> &'b i64 { return other; } } fn main() { let n = N { x: 1 }; let y = 2; let r = n.get(&y); let v = *r; }",
        )
        .expect("alpha-equivalent trait/impl lifetimes check");
        // A different region structure is rejected.
        assert!(
            error("trait Get { fn get<'a>(&self, other: &'a i64) -> &'a i64; } struct N { x: i64 } impl Get for N { fn get(&self, other: &i64) -> &i64 { return other; } } fn main() {}")
                .message
                .contains("does not match trait")
        );
        // `&'a dyn Trait` carries a region; elided `&self` returns adopt the
        // receiver's region at the call.
        analyze_source(
            "trait Get { fn get(&self) -> &i64; } struct N { x: i64 } impl Get for N { fn get(&self) -> &i64 { return &self.x; } } fn wrap<'a>(n: &'a N) -> &'a dyn Get { return &*n; } fn main() { let n = N { x: 1 }; let o = wrap(&n); let v = *o.get(); }",
        )
        .expect("dyn receiver region propagates to elided returns");
        // Unused and undeclared method lifetimes are diagnosed.
        assert!(
            error("struct S { x: i64 } impl S { fn f<'a>(&self) {} } fn main() {}")
                .message
                .contains("lifetime parameter `'a` is never used")
        );
        assert!(
            error("struct S { x: i64 } impl S { fn f(&self, r: &'a i64) {} } fn main() {}")
                .message
                .contains("undeclared lifetime")
        );
    }

    #[test]
    fn checks_region_meet_binding() {
        // Repeated bindings of one lifetime take the meet: a named region
        // and a local borrow resolve to the local region, which cannot
        // escape through the return.
        analyze_source(
            "fn pick<'a>(a: &'a i64, b: &'a i64) -> i64 { let x = 1; return pick(a, &x) + *b; } fn main() {}",
        )
        .expect("named/local meet binds the shorter region");
        assert!(
            error("fn pick<'a>(a: &'a i64, b: &'a i64) -> &'a i64 { return a; } fn wrap<'x>(a: &'x i64) -> &'x i64 { let y = 2; return pick(a, &y); } fn main() {}")
                .message
                .contains("cannot return a reference to a local variable")
        );
        // `'static` meets any region to the shorter one.
        analyze_source(
            "static Y: i64 = 9; fn pick<'a>(a: &'a i64, b: &'a i64) -> i64 { return pick(a, &Y); } fn main() { let x = 1; pick(&x, &Y); }",
        )
        .expect("static meets a local region");
    }

    #[test]
    fn checks_move_semantics() {
        // Dereferences, indexing, reborrows, and `&mut` call arguments read a
        // mutable reference binding without moving it; shared references are
        // `Copy` and never move.
        analyze_source(
            "fn bump(r: &mut i64) { *r = *r + 1; } fn main() { let mut x = 1; let r = &mut x; *r = 5; *r = 6; bump(r); bump(r); let mut arr = [1, 2]; let s: &mut [i64] = &mut arr; s[0] = 7; s[1] = 8; let v = s[0] + s[1]; }",
        )
        .expect("place uses and implicit reborrows do not move");
        analyze_source(
            "fn take(r: &mut i64) -> &mut i64 { return r; } fn main() { let mut x = 1; let r = take(&mut x); let r2 = r; *r2 = 9; let v = *r2; }",
        )
        .expect("moving a returned mutable reference into a new binding checks");
        analyze_source(
            "struct C { v: i64 } impl C { fn bump(&mut self) { self.v = self.v + 1; } } fn main() { let mut c = C { v: 0 }; let r = &mut c; r.bump(); r.bump(); }",
        )
        .expect("method receivers reborrow rather than move");
        analyze_source(
            "fn shared(r: &i64) -> &i64 { return r; } fn main() { let x = 1; let a = shared(&x); let b = a; let c = a; let v = *b + *c; }",
        )
        .expect("shared references are Copy");
        // `let r2 = r` moves the `&mut`; the pointee stays borrowed through
        // `r2`'s propagated loans.
        assert!(
            error("fn main() { let mut x = 1; let r = &mut x; let r2 = r; let v = *r; }")
                .message
                .contains("use of moved value `r`")
        );
        assert!(
            error("fn bump(r: &mut i64) {} fn main() { let mut x = 1; let r = &mut x; let r2 = r; bump(r); }")
                .message
                .contains("use of moved value `r`")
        );
        assert!(
            error("fn main() { let mut x = 1; let mut y = 2; let mut r2 = &mut y; let r = &mut x; r2 = r; let v = *r; }")
                .message
                .contains("use of moved value `r`")
        );
        assert!(
            error("fn f(r: &mut i64) -> &mut i64 { let q = r; return r; } fn main() {}")
                .message
                .contains("use of moved value `r`")
        );
        assert!(
            error("fn main() { let mut x = 1; let r = &mut x; let a = [r, r]; }")
                .message
                .contains("use of moved value `r`")
        );
        // A moved `&mut` still holds its pointee loan through the new
        // binding: writing `x` while `r2` is live is rejected.
        assert!(error(
            "fn main() { let mut x = 1; let r = &mut x; let r2 = r; x = 5; let v = *r2; }"
        )
        .message
        .contains("because it is borrowed"));
        // Two `&mut` reborrows of one place in a single call conflict.
        assert!(
            error("fn two(a: &mut i64, b: &mut i64) {} fn main() { let mut x = 1; let r = &mut x; two(r, r); }")
                .message
                .contains("mutably borrowed")
        );
        // Moving into an array element then using the binding again fails.
        assert!(
            error("fn main() { let mut x = 1; let r = &mut x; let a = [r]; let b = r; }")
                .message
                .contains("use of moved value `r`")
        );
        // Moves out of aggregates are tracked per place: reading a
        // `&mut` field moves it, siblings stay usable, and the whole
        // aggregate or the moved field cannot be read again.
        analyze_source(
            "struct Pair { a: &'static mut i64, b: &'static mut i64 } static mut X: i64 = 1; static mut Y: i64 = 2; fn main() { let mut p = Pair { a: &mut X, b: &mut Y }; let r = p.a; *r = 5; let s = p.b; *s = 6; }",
        )
        .expect("sibling mutable fields move independently");
        assert!(
            error("struct Pair { a: &'static mut i64, b: i64 } static mut X: i64 = 1; fn main() { let mut p = Pair { a: &mut X, b: 2 }; let r = p.a; let v = p.a; }")
                .message
                .contains("use of moved value `p.a`")
        );
        assert!(
            error("struct Pair { a: &'static mut i64, b: i64 } static mut X: i64 = 1; fn main() { let p = Pair { a: &mut X, b: 2 }; let r = p.a; let q = p; }")
                .message
                .contains("use of moved value `p`")
        );
        // Auto-deref and explicit deref name the same place.
        assert!(
            error("struct Pair { a: &'static mut i64 } static mut X: i64 = 1; fn f(p: &mut Pair) { let r = p.a; let s = (*p).a; } fn main() {}")
                .message
                .contains("use of moved value")
        );
        // Moving through a dereference is tracked: `*p` yields the `&mut`
        // stored behind `p`, and reading it again conflicts.
        analyze_source(
            "fn main() { let mut x = 1; let mut y = 2; let mut inner = &mut x; let p = &mut inner; let r = *p; *r = 5; let q = &mut y; *p = q; let z = *p; *z = 7; }",
        )
        .expect("deref place moves check");
        assert!(
            error("fn main() { let mut x = 1; let mut inner = &mut x; let p = &mut inner; let r = *p; let s = *p; }")
                .message
                .contains("use of moved value `*p`")
        );
        // Indexing moves the element place (index-insensitive: any index
        // move marks the array's element place).
        assert!(
            error("fn main() { let mut x = 1; let mut y = 2; let a = [&mut x, &mut y]; let r = a[0]; let s = a[1]; }")
                .message
                .contains("use of moved value `a[i]`")
        );
        // Reinitializing a moved `let mut` binding is allowed.
        analyze_source(
            "fn main() { let mut x = 1; let mut y = 2; let mut r = &mut x; let a = r; r = &mut y; *r = 5; }",
        )
        .expect("reinitializing a moved binding checks");
    }

    #[test]
    fn checks_static_borrow_aggregates() {
        // `'static` borrows may be stored in struct fields and enum payloads;
        // field access yields the stored reference.
        analyze_source(
            "struct Holder { r: &'static i64, n: i64 } static X: i64 = 7; fn main() { let h = Holder { r: &X, n: 1 }; let v = *h.r + h.n; let w = h.r; }",
        )
        .expect("'static reference struct field checks");
        analyze_source(
            "enum E { V(&'static i64), N } static X: i64 = 3; fn main() { let e = E::V(&X); let v = match e { E::V(r) => *r, E::N => 0 }; }",
        )
        .expect("'static reference enum payload checks");
        analyze_source(
            "struct Outer { inner: Inner } struct Inner { r: &'static i64 } static X: i64 = 4; fn main() { let o = Outer { inner: Inner { r: &X } }; let v = *o.inner.r; }",
        )
        .expect("nested 'static borrow fields check");
        // A shared `'static` borrow stored in an aggregate keeps its pointee
        // borrowed under the aggregate binding's lifetime: writing the
        // `static mut` while `h` is live conflicts.
        assert!(error(
            "struct Holder { r: &'static i64 } static mut X: i64 = 1; fn main() { let h = Holder { r: &X }; X = 5; let v = *h.r; }"
        )
        .message
        .contains("because it is borrowed"));
        // Once `h` is dead the write is allowed again.
        analyze_source(
            "struct Holder { r: &'static i64 } static mut X: i64 = 1; fn main() { let h = Holder { r: &X }; let v = *h.r; X = 5; }",
        )
        .expect("borrow expires at the aggregate's last use");
        // Aggregates of shared `'static` borrows stay `Copy`.
        analyze_source(
            "struct Holder { r: &'static i64 } static X: i64 = 1; fn main() { let h = Holder { r: &X }; let h2 = h; let v = *h.r + *h2.r; }",
        )
        .expect("shared-'static aggregates are Copy");
        // Mutable `'static` borrows are allowed: aggregates containing them
        // are non-`Copy` and place-level move tracking keeps them
        // single-owned.
        analyze_source(
            "struct Holder { r: &'static mut i64 } static mut X: i64 = 1; fn main() { let h = Holder { r: &mut X }; *h.r = 5; }",
        )
        .expect("mutable 'static struct field checks");
        analyze_source("enum E { V(&'static mut [i64]) } fn main() {}")
            .expect("mutable 'static enum payload checks");
        // Reading the field moves the `&mut` out; the aggregate's other
        // fields stay usable.
        analyze_source(
            "struct Pair { a: &'static mut i64, b: i64 } static mut X: i64 = 1; fn main() { let mut p = Pair { a: &mut X, b: 2 }; let r = p.a; *r = 5; let v = p.b; }",
        )
        .expect("moving a mutable field out of an aggregate checks");
        assert!(
            error("struct Pair { a: &'static mut i64, b: i64 } static mut X: i64 = 1; fn main() { let mut p = Pair { a: &mut X, b: 2 }; let r = p.a; let s = p.a; }")
                .message
                .contains("use of moved value `p.a`")
        );
        // Moving the whole aggregate moves every borrow field inside it.
        assert!(
            error("struct Pair { a: &'static mut i64, b: i64 } static mut X: i64 = 1; fn main() { let p = Pair { a: &mut X, b: 2 }; let q = p; let r = p.a; }")
                .message
                .contains("use of moved value")
        );
        // Reinitializing a moved place revives it.
        analyze_source(
            "struct Pair { a: &'static mut i64, b: i64 } static mut X: i64 = 1; static mut Y: i64 = 2; fn main() { let mut p = Pair { a: &mut X, b: 2 }; let r = p.a; p.a = &mut Y; *p.a = 5; }",
        )
        .expect("reinitializing a moved field checks");
        // Non-'static borrows are allowed in aggregate storage: elided
        // regions infer per use, and `'a` parameters give named regions.
        analyze_source(
            "struct S { r: &i64 } fn main() { let x = 1; let s = S { r: &x }; let v = *s.r; }",
        )
        .expect("elided-region borrow field checks");
        analyze_source("struct S<'a> { r: &'a i64 } fn main() { let x = 1; let s = S { r: &x }; let v = *s.r; }")
            .expect("lifetime-parameter borrow field checks");
        analyze_source("struct S { r: &'static [i64] } fn main() {}")
            .expect("'static slice field checks");
        // A local borrow cannot be stored in a `'static` field.
        assert!(error(
            "struct Holder { r: &'static i64 } fn main() { let x = 1; let h = Holder { r: &x }; }"
        )
        .message
        .contains("expected `&'static i64`"));
        // Signature lifetimes do not leak into aggregate field types.
        assert!(error(
            "struct S { r: &'a i64 } fn f<'a>(x: &'a i64) -> i64 { let s = S { r: x }; return 0; } fn main() {}"
        )
        .message
        .contains("undeclared lifetime"));
    }

    #[test]
    fn checks_lifetime_parameter_aggregates() {
        // Structs and enums declare lifetime parameters; literals infer the
        // concrete region from their field initializers.
        analyze_source(
            "struct Ref<'a> { r: &'a i64, n: i64 } fn make<'a>(x: &'a i64, n: i64) -> Ref<'a> { return Ref { r: x, n: n }; } fn get<'a>(s: Ref<'a>) -> &'a i64 { return s.r; } fn main() { let x = 1; let s = make(&x, 2); let v = *get(s) + s.n; }",
        )
        .expect("lifetime struct through signatures checks");
        analyze_source(
            "enum Choice<'a> { Yes(&'a i64), No } fn main() { let x = 1; let c = Choice::Yes(&x); let v = match c { Choice::Yes(r) => *r, Choice::No => 0 }; let d = Choice::No; }",
        )
        .expect("lifetime enum variant checks");
        // Nested lifetime aggregates resolve per-instance.
        analyze_source(
            "struct Inner<'a> { v: &'a i64 } struct Outer<'a> { inner: Inner<'a>, tag: &'a i64 } fn main() { let x = 1; let o = Outer { inner: Inner { v: &x }, tag: &x }; let v = *o.inner.v + *o.tag; }",
        )
        .expect("nested lifetime aggregates check");
        // Mixed lifetime and type parameters.
        analyze_source(
            "struct Pair<'a, T> { r: &'a T, v: T } fn main() { let x = 1; let p = Pair { r: &x, v: 2 }; let a = *p.r + p.v; let q: Pair<'_, i64> = p; let b = *q.r; }",
        )
        .expect("mixed lifetime and type parameters check");
        // Slice, mutable, and trait-object fields carry regions too.
        analyze_source(
            "struct S<'a> { data: &'a [i64] } fn sum<'a>(s: S<'a>) -> i64 { return s.data[0]; } fn main() { let values = [1, 2, 3]; let s = S { data: &values }; let v = sum(s); }",
        )
        .expect("slice field with lifetime checks");
        analyze_source(
            "struct M<'a> { r: &'a mut i64 } fn bump<'a>(m: M<'a>) { *m.r = *m.r + 1; } fn main() { let mut x = 1; let m = M { r: &mut x }; bump(m); }",
        )
        .expect("mutable lifetime field checks");
        analyze_source(
            "trait Value { fn value(&self) -> i64; } struct N { x: i64 } impl Value for N { fn value(&self) -> i64 { return self.x; } } struct O<'a> { o: &'a dyn Value } fn main() { let n = N { x: 4 }; let o = O { o: &n }; let v = o.o.value(); }",
        )
        .expect("dyn field with lifetime checks");
        // An explicit annotation pins the region: `Ref<'static>` only
        // accepts `'static` borrows, and covariant regions flow through
        // signatures both ways.
        analyze_source(
            "struct Ref<'a> { r: &'a i64 } static X: i64 = 9; fn id<'a>(s: Ref<'a>) -> Ref<'a> { return s; } fn main() { let s: Ref<'static> = Ref { r: &X }; let t = id(s); let v = *t.r; }",
        )
        .expect("'static annotation and covariant flow check");
        // Rejections: unused and undeclared lifetime parameters, arity,
        // and region mismatches.
        assert!(error("struct Bad<'a, 'b> { r: &'a i64 } fn main() {}")
            .message
            .contains("`'b` is never used"));
        assert!(
            error("struct Bad<'a> { r: &'b i64 } fn main() {}")
                .message
                .contains("undeclared lifetime ` 'b`")
                || error("struct Bad<'a> { r: &'b i64 } fn main() {}")
                    .message
                    .contains("undeclared lifetime `'b`")
        );
        assert!(
            error("struct Ref<'a> { r: &'a i64 } fn main() { let s: Ref = Ref { r: &1 }; }")
                .message
                .contains("lifetime argument(s)")
        );
        assert!(error("struct Ref<'a> { r: &'a i64 } fn main() { let s: Ref<'static, 'static> = Ref { r: &1 }; }")
            .message
            .contains("expects 1 lifetime argument(s) but 2"));
        // A local borrow cannot be stored through a `'static` annotation.
        assert!(error(
            "struct Ref<'a> { r: &'a i64 } fn main() { let x = 1; let s: Ref<'static> = Ref { r: &x }; }"
        )
        .message
        .contains("expected `Ref<'static>`"));
        // Distinct named regions cannot unify.
        assert!(error(
            "struct Ref<'a> { r: &'a i64 } fn f<'a, 'b>(x: Ref<'a>, y: Ref<'b>) -> Ref<'a> { return y; } fn main() {}"
        )
        .message
        .contains("expected `Ref<'r"));
    }
}
