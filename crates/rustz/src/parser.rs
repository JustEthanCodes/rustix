//! Recursive-descent parser for the rustz language subset.
//!
//! Grammar (informal):
//!
//! ```text
//! program   := item*
//! item      := "pub"? (struct | enum | fn | const-item | static-item | mod | use)
//! mod       := "mod" ident "{" item* "}"
//! use       := "use" path ("as" ident)? ";"
//! path      := ident ("::" ident)*
//! struct    := "struct" ident "{" (["pub"] ident ":" type ","?)* "}"
//! enum      := "enum" ident "{" (ident ("(" type ("," type)* ","? ")")? ","?)* "}"
//! fn        := "fn" ident "(" params? ")" ("->" type)? block
//! params    := param ("," param)* ","?
//! param     := ident ":" type
//! const-item  := "const" ident ":" type "=" expr ";"
//! static-item := "static" "mut"? ident ":" type "=" expr ";"
//! type      := path | "()" | "!" | path "<" type ("," type)* ","? ">"
//!            | "[" type ";" int "]" | "&" "mut"? type | "&" "mut"? "[" type "]"
//!            | "&" "mut"? "dyn" path
//! trait     := "trait" ident "{" ("fn" ident "(" receiver ("," params)? ")" ("->" type)? ";")* "}"
//! impl      := "impl" type ("for" type)? "{" impl-method* "}"
//! receiver  := "self" | "&" "self" | "&" "mut" "self"
//! block     := "{" stmt* "}"
//! stmt      := let | if | while | loop | for | break | continue | return | assign | expr ";"
//! let       := "let" "mut"? ident (":" type)? "=" expr ";"
//! if        := "if" ("let" pattern "=" | ) expr block ("else" (if | block))? ";"?
//! while     := "while" ("let" pattern "=" | ) expr block ";"?
//! loop      := "loop" block ";"?
//! for       := "for" ident "in" expr (".." | "..=") expr block ";"?
//! break     := "break" ";"
//! continue  := "continue" ";"
//! return    := "return" expr? ";"
//! assign    := place "=" expr ";"
//! place     := postfix
//! expr      := cast (binary-op cast)*          (precedence climbing)
//! cast      := unary ("as" type)*
//! unary     := ("-" | "!" | "*") unary | "&" "mut"? unary | postfix
//! postfix   := primary (("." ident "(" args? ")") | ("." ident) | ("[" expr "]"))*
//!
//! Method calls (`.name(args)`) are parsed as `ExprKind::MethodCall` and resolved to
//! trait/inherent methods by the checker; `.len()` on arrays, slices, and `str` is a
//! built-in fallback.
//! primary   := int | string | "true" | "false" | path | path "(" args? ")"
//!            | path "{" (ident (":" expr)? ","?)* "}"
//!            | "[" (expr ("," expr)* ","? | expr ";" int) "]"
//!            | "match" expr "{" (pattern "=>" (block | expr) ","?)+ "}" | "(" expr ")"
//! pattern   := wildcard | binding | literal | enum-pattern | struct-pattern
//! literal   := int | "-" int | "true" | "false"
//! wildcard  := "_"
//! binding   := ident
//! enum-pattern   := path "(" pattern ("," pattern)* ","? ")" | path
//! struct-pattern := path "{" (ident (":" pattern)? ","?)* "}"
//! ```
//!
//! `else if` is desugared into an `else` block containing the nested `if`, and
//! `if let` is represented as its own statement. Struct literals are disabled
//! directly inside `if`/`while`/`match` scrutinee positions (where `{` opens a
//! block) and re-enabled inside parentheses, matching Rust.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::ast::{
    qualified_name, BinOp, Block, Bound, EnumDef, Expr, ExprKind, FieldDef, FieldInit, FnDef,
    ImplBlock, ImplMethod, Item, MatchArm, MatchBody, ModuleDecl, Param, Pattern, Program,
    Receiver, Stmt, StructDef, StructPatternField, TraitDef, TraitMethodSig, TypeExpr,
    TypeExprKind, TypeParam, UnaryOp, UseDecl, VariantDef,
};
use crate::diag::{Diagnostic, Span};
use crate::lexer::{lex_in_file, Token, TokenKind};
use crate::types::{ItemKind, Ty};

/// Lexes and parses one source text (file id 0) into a [`Program`].
pub fn parse_source(source: &str) -> Result<Program, Diagnostic> {
    parse_source_in_file(source, 0)
}

/// Lexes and parses one source text tagged with `file`.
pub fn parse_source_in_file(source: &str, file: u32) -> Result<Program, Diagnostic> {
    let mut parser = Parser {
        tokens: lex_in_file(source, file)?,
        position: 0,
        struct_literals_allowed: true,
    };
    let mut program = empty_program();
    parser.parse_module_items("", &mut program, false)?;
    Ok(program)
}

/// Parses the body of an external module file (`mod name;`) as module
/// `module_path`, tagging spans with `file`.
pub fn parse_module_source(
    module_path: &str,
    source: &str,
    file: u32,
) -> Result<Program, Diagnostic> {
    let mut parser = Parser {
        tokens: lex_in_file(source, file)?,
        position: 0,
        struct_literals_allowed: true,
    };
    let mut program = empty_program();
    parser.parse_module_items(module_path, &mut program, false)?;
    Ok(program)
}

fn empty_program() -> Program {
    Program {
        structs: Vec::new(),
        enums: Vec::new(),
        traits: Vec::new(),
        impls: Vec::new(),
        items: Vec::new(),
        functions: Vec::new(),
        modules: Vec::new(),
        uses: Vec::new(),
        prelude_types: Vec::new(),
        prelude_values: Vec::new(),
    }
}

fn same_tag(left: &TokenKind, right: &TokenKind) -> bool {
    core::mem::discriminant(left) == core::mem::discriminant(right)
}

struct Parser {
    tokens: Vec<Token>,
    position: usize,
    /// Struct literals are ambiguous with block openers in `if`/`while`
    /// conditions (`if flag { ... }`), so they are disabled there unless
    /// parenthesized, matching Rust.
    struct_literals_allowed: bool,
}

impl Parser {
    fn current(&self) -> &Token {
        &self.tokens[self.position]
    }

    fn kind(&self) -> &TokenKind {
        &self.current().kind
    }

    fn span(&self) -> Span {
        self.current().span
    }

    fn advance(&mut self) -> Token {
        let token = self.current().clone();
        if self.position + 1 < self.tokens.len() {
            self.position += 1;
        }
        token
    }

    fn eat(&mut self, kind: &TokenKind) -> Option<Token> {
        if same_tag(self.kind(), kind) {
            Some(self.advance())
        } else {
            None
        }
    }

    fn expect(&mut self, kind: &TokenKind) -> Result<Token, Diagnostic> {
        match self.eat(kind) {
            Some(token) => Ok(token),
            None => Err(self.unexpected(&format!("expected {}", kind.describe()))),
        }
    }

    fn unexpected(&self, expectation: &str) -> Diagnostic {
        Diagnostic::new(
            format!("{expectation}, found {}", self.kind().describe()),
            self.span(),
        )
    }

    fn expect_ident(&mut self) -> Result<(String, Span), Diagnostic> {
        match self.kind().clone() {
            TokenKind::Ident(name) => {
                let span = self.span();
                self.advance();
                Ok((name, span))
            }
            _ => Err(self.unexpected("expected an identifier")),
        }
    }

    /// Parses module-level declarations until EOF (root) or `}` (nested).
    fn parse_module_items(
        &mut self,
        module: &str,
        program: &mut Program,
        nested: bool,
    ) -> Result<(), Diagnostic> {
        loop {
            if nested && same_tag(self.kind(), &TokenKind::RBrace) {
                self.advance();
                return Ok(());
            }
            if !nested && same_tag(self.kind(), &TokenKind::Eof) {
                return Ok(());
            }
            let start = self.span();
            let public = self.eat(&TokenKind::Pub).is_some();
            match self.kind() {
                TokenKind::Mod => {
                    self.advance();
                    let (name, _name_span) = self.expect_ident()?;
                    let child = qualified_name(module, &name);
                    if self.eat(&TokenKind::LBrace).is_some() {
                        program.modules.push(ModuleDecl {
                            path: child.clone(),
                            public,
                            external: false,
                            span: start,
                        });
                        self.parse_module_items(&child, program, true)?;
                    } else if self.eat(&TokenKind::Semicolon).is_some() {
                        let end = self.tokens[self.position.saturating_sub(1)].span;
                        program.modules.push(ModuleDecl {
                            path: child,
                            public,
                            external: true,
                            span: start.cover(end),
                        });
                    } else {
                        return Err(self.unexpected("expected `{` or `;` after module name"));
                    }
                }
                TokenKind::Use => {
                    if public {
                        return Err(Diagnostic::new(
                            "`pub use` is not supported in rustz 0.1",
                            start,
                        ));
                    }
                    self.advance();
                    let (path, _path_span) = self.parse_path_string()?;
                    let alias = if self.eat(&TokenKind::As).is_some() {
                        self.expect_ident()?.0
                    } else {
                        match path.rsplit("::").next() {
                            Some(segment) => String::from(segment),
                            None => String::from(&path),
                        }
                    };
                    let end = self.expect(&TokenKind::Semicolon)?.span;
                    program.uses.push(UseDecl {
                        module: String::from(module),
                        path,
                        alias,
                        span: start.cover(end),
                    });
                }
                TokenKind::Struct => {
                    let mut definition = self.parse_struct()?;
                    definition.module = String::from(module);
                    definition.public = public;
                    program.structs.push(definition);
                }
                TokenKind::Enum => {
                    let mut definition = self.parse_enum()?;
                    definition.module = String::from(module);
                    definition.public = public;
                    program.enums.push(definition);
                }
                TokenKind::Trait => {
                    let mut definition = self.parse_trait()?;
                    definition.module = String::from(module);
                    definition.public = public;
                    program.traits.push(definition);
                }
                TokenKind::Impl => {
                    if public {
                        return Err(Diagnostic::new(
                            "`pub` is not allowed on `impl` blocks",
                            start,
                        ));
                    }
                    let mut block = self.parse_impl()?;
                    block.module = String::from(module);
                    program.impls.push(block);
                }
                TokenKind::Fn => {
                    let mut function = self.parse_function()?;
                    function.module = String::from(module);
                    function.public = public;
                    program.functions.push(function);
                }
                TokenKind::Const | TokenKind::Static => {
                    let mut item = self.parse_item()?;
                    item.module = String::from(module);
                    item.public = public;
                    program.items.push(item);
                }
                _ => {
                    return Err(self.unexpected(
                        "expected `struct`, `enum`, `trait`, `impl`, `fn`, `const`, `static`, `mod`, or `use`",
                    ));
                }
            }
        }
    }

    /// Parses an identifier path `a::b::c` into one string plus its span.
    fn parse_path_string(&mut self) -> Result<(String, Span), Diagnostic> {
        let (first, first_span) = self.expect_ident()?;
        let mut path = first;
        let mut span = first_span;
        while same_tag(self.kind(), &TokenKind::ColonColon) {
            // `::<` is a turbofish; leave it for the caller (not used in
            // type positions, but keeps path parsing predictable).
            let next = (self.position + 1).min(self.tokens.len() - 1);
            if same_tag(&self.tokens[next].kind, &TokenKind::Lt) {
                break;
            }
            self.advance();
            let (segment, segment_span) = self.expect_ident()?;
            path.push_str("::");
            path.push_str(&segment);
            span = span.cover(segment_span);
        }
        Ok((path, span))
    }

    /// Parses type parameters `"<" ident (":" bound ("+" bound)*)? ("," ...)* ">"`
    /// if present. Lifetime parameters are rejected here; only functions may
    /// declare them (see [`Self::parse_function_generics`]).
    fn parse_type_parameters(&mut self) -> Result<Vec<TypeParam>, Diagnostic> {
        if !same_tag(self.kind(), &TokenKind::Lt) {
            return Ok(Vec::new());
        }
        let start = self.span();
        self.advance();
        let mut parameters: Vec<TypeParam> = Vec::new();
        loop {
            if same_tag(self.kind(), &TokenKind::Gt) {
                self.advance();
                break;
            }
            if matches!(self.kind(), TokenKind::Lifetime(_)) {
                return Err(Diagnostic::new(
                    "lifetime parameters are only supported on functions, methods, structs, and enums in rustz 0.1",
                    self.span(),
                ));
            }
            self.parse_type_parameter(&mut parameters)?;
            if self.eat(&TokenKind::Comma).is_some() {
                continue;
            }
            self.expect_type_gt()?;
            break;
        }
        if parameters.is_empty() {
            return Err(Diagnostic::new(
                "type parameter list cannot be empty",
                start,
            ));
        }
        Ok(parameters)
    }

    /// Parses the generic parameter list of a function: lifetime parameters
    /// first (`<'a, 'b>`), then type parameters. Returns both lists.
    fn parse_function_generics(&mut self) -> Result<(Vec<String>, Vec<TypeParam>), Diagnostic> {
        if !same_tag(self.kind(), &TokenKind::Lt) {
            return Ok((Vec::new(), Vec::new()));
        }
        let start = self.span();
        self.advance();
        let mut lifetimes: Vec<String> = Vec::new();
        let mut parameters: Vec<TypeParam> = Vec::new();
        loop {
            if same_tag(self.kind(), &TokenKind::Gt) {
                self.advance();
                break;
            }
            match self.kind().clone() {
                TokenKind::Lifetime(name) => {
                    if !parameters.is_empty() {
                        return Err(Diagnostic::new(
                            "lifetime parameters must precede type parameters",
                            self.span(),
                        ));
                    }
                    let span = self.span();
                    self.advance();
                    if name == "static" || name == "_" {
                        return Err(Diagnostic::new(
                            format!("`'{name}` cannot be used as a lifetime parameter name"),
                            span,
                        ));
                    }
                    if lifetimes.iter().any(|existing| *existing == name) {
                        return Err(Diagnostic::new(
                            format!("lifetime parameter `'{name}` is declared more than once"),
                            span,
                        ));
                    }
                    lifetimes.push(name);
                }
                _ => self.parse_type_parameter(&mut parameters)?,
            }
            if self.eat(&TokenKind::Comma).is_some() {
                continue;
            }
            self.expect_type_gt()?;
            break;
        }
        if lifetimes.is_empty() && parameters.is_empty() {
            return Err(Diagnostic::new(
                "generic parameter list cannot be empty",
                start,
            ));
        }
        Ok((lifetimes, parameters))
    }

    /// Parses the generic parameter list of a trait or impl method:
    /// lifetime parameters only (`fn m<'a>(...)`). Type parameters on
    /// methods remain unsupported in rustz 0.1.
    fn parse_method_generics(&mut self) -> Result<Vec<String>, Diagnostic> {
        let (lifetimes, type_params) = self.parse_function_generics()?;
        if !type_params.is_empty() {
            return Err(Diagnostic::new(
                "type parameters on methods are not supported in rustz 0.1",
                self.span(),
            ));
        }
        Ok(lifetimes)
    }

    /// Parses one `ident (":" bound ("+" bound)*)?` type parameter into
    /// `parameters`.
    fn parse_type_parameter(&mut self, parameters: &mut Vec<TypeParam>) -> Result<(), Diagnostic> {
        let (name, span) = self.expect_ident()?;
        if parameters.iter().any(|existing| existing.name == name) {
            return Err(Diagnostic::new(
                format!("type parameter `{name}` is declared more than once"),
                span,
            ));
        }
        if Ty::from_primitive_name(&name).is_some() {
            return Err(Diagnostic::new(
                format!("type parameter `{name}` conflicts with a built-in type"),
                span,
            ));
        }
        if name == "Self" {
            return Err(Diagnostic::new("type parameter `Self` is reserved", span));
        }
        let mut bounds = Vec::new();
        if self.eat(&TokenKind::Colon).is_some() {
            loop {
                let (path, bound_span) = self.parse_path_string()?;
                bounds.push(Bound {
                    path,
                    span: bound_span,
                });
                if self.eat(&TokenKind::Plus).is_some() {
                    continue;
                }
                break;
            }
        }
        parameters.push(TypeParam { name, bounds });
        Ok(())
    }

    /// Consumes one `>` in a type argument list, splitting a `>>` token when
    /// nested generic arguments close together.
    fn expect_type_gt(&mut self) -> Result<Span, Diagnostic> {
        match self.kind() {
            TokenKind::Gt => Ok(self.advance().span),
            TokenKind::Shr => {
                let token = self.current().clone();
                let span =
                    Span::new_in_file(token.span.file, token.span.start, token.span.start + 1);
                let remainder =
                    Span::new_in_file(token.span.file, token.span.start + 1, token.span.end);
                self.tokens[self.position] = Token {
                    kind: TokenKind::Gt,
                    span: remainder,
                };
                Ok(span)
            }
            _ => Err(self.unexpected("expected `>`")),
        }
    }

    /// Parses a generic argument list in a type position: lifetime arguments
    /// (`'a`, `'static`, `'_`) first, then type arguments. Returns both lists
    /// and the closing `>` span.
    fn parse_generic_argument_list(
        &mut self,
    ) -> Result<(Vec<String>, Vec<TypeExpr>, Span), Diagnostic> {
        let mut lifetimes = Vec::new();
        let mut arguments = Vec::new();
        loop {
            match self.kind().clone() {
                TokenKind::Lifetime(name) => {
                    if !arguments.is_empty() {
                        return Err(Diagnostic::new(
                            "lifetime arguments must precede type arguments",
                            self.span(),
                        ));
                    }
                    self.advance();
                    lifetimes.push(name);
                }
                _ => arguments.push(self.parse_type()?),
            }
            if self.eat(&TokenKind::Comma).is_some() {
                if matches!(self.kind(), TokenKind::Gt | TokenKind::Shr) {
                    let end = self.expect_type_gt()?;
                    return Ok((lifetimes, arguments, end));
                }
                continue;
            }
            let end = self.expect_type_gt()?;
            return Ok((lifetimes, arguments, end));
        }
    }

    fn parse_enum(&mut self) -> Result<EnumDef, Diagnostic> {
        self.expect(&TokenKind::Enum)?;
        let (name, name_span) = self.expect_ident()?;
        let (lifetime_params, type_params) = self.parse_function_generics()?;
        self.expect(&TokenKind::LBrace)?;
        let mut variants = Vec::new();
        loop {
            if self.eat(&TokenKind::RBrace).is_some() {
                break;
            }
            let (variant_name, variant_span) = self.expect_ident()?;
            let mut fields = Vec::new();
            if self.eat(&TokenKind::LParen).is_some() {
                loop {
                    if self.eat(&TokenKind::RParen).is_some() {
                        break;
                    }
                    fields.push(self.parse_type()?);
                    if self.eat(&TokenKind::Comma).is_some() {
                        continue;
                    }
                    self.expect(&TokenKind::RParen)?;
                    break;
                }
            }
            variants.push(VariantDef {
                name: variant_name,
                name_span: variant_span,
                fields,
            });
            if self.eat(&TokenKind::Comma).is_some() {
                continue;
            }
            self.expect(&TokenKind::RBrace)?;
            break;
        }
        Ok(EnumDef {
            module: String::new(),
            public: false,
            lifetime_params,
            type_params,
            name,
            name_span,
            variants,
        })
    }

    fn parse_struct(&mut self) -> Result<StructDef, Diagnostic> {
        self.expect(&TokenKind::Struct)?;
        let (name, name_span) = self.expect_ident()?;
        let (lifetime_params, type_params) = self.parse_function_generics()?;
        self.expect(&TokenKind::LBrace)?;
        let mut fields = Vec::new();
        loop {
            if self.eat(&TokenKind::RBrace).is_some() {
                break;
            }
            let public = self.eat(&TokenKind::Pub).is_some();
            let (field_name, field_span) = self.expect_ident()?;
            self.expect(&TokenKind::Colon)?;
            let ty = self.parse_type()?;
            fields.push(FieldDef {
                name: field_name,
                name_span: field_span,
                public,
                ty,
            });
            if self.eat(&TokenKind::Comma).is_some() {
                continue;
            }
            self.expect(&TokenKind::RBrace)?;
            break;
        }
        Ok(StructDef {
            module: String::new(),
            public: false,
            lifetime_params,
            type_params,
            name,
            name_span,
            fields,
        })
    }

    fn parse_trait(&mut self) -> Result<TraitDef, Diagnostic> {
        self.expect(&TokenKind::Trait)?;
        let (name, name_span) = self.expect_ident()?;
        self.expect(&TokenKind::LBrace)?;
        let mut methods = Vec::new();
        loop {
            if self.eat(&TokenKind::RBrace).is_some() {
                break;
            }
            methods.push(self.parse_trait_method()?);
        }
        Ok(TraitDef {
            module: String::new(),
            public: false,
            name,
            name_span,
            methods,
        })
    }

    fn parse_trait_method(&mut self) -> Result<TraitMethodSig, Diagnostic> {
        self.expect(&TokenKind::Fn)?;
        let (name, name_span) = self.expect_ident()?;
        let lifetime_params = self.parse_method_generics()?;
        let (receiver, params) = self.parse_method_parameters()?;
        let ret = if self.eat(&TokenKind::Arrow).is_some() {
            Some(self.parse_type()?)
        } else {
            None
        };
        let default_body = if same_tag(self.kind(), &TokenKind::LBrace) {
            Some(self.parse_block()?)
        } else {
            self.expect(&TokenKind::Semicolon)?;
            None
        };
        Ok(TraitMethodSig {
            name,
            name_span,
            lifetime_params,
            receiver,
            params,
            ret,
            default_body,
        })
    }

    fn parse_impl(&mut self) -> Result<ImplBlock, Diagnostic> {
        self.expect(&TokenKind::Impl)?;
        let type_params = self.parse_type_parameters()?;
        let first_type = self.parse_type()?;
        let (trait_name, trait_span, target) = if self.eat(&TokenKind::For).is_some() {
            let trait_name = match &first_type.kind {
                TypeExprKind::Named(name) => name.clone(),
                _ => {
                    return Err(Diagnostic::new(
                        "trait name in `impl` must be a plain path",
                        first_type.span,
                    ));
                }
            };
            let trait_span = first_type.span;
            let target = self.parse_type()?;
            (Some(trait_name), trait_span, target)
        } else {
            let span = first_type.span;
            (None, span, first_type)
        };
        let target_span = target.span;
        self.expect(&TokenKind::LBrace)?;
        let mut methods = Vec::new();
        loop {
            if self.eat(&TokenKind::RBrace).is_some() {
                break;
            }
            methods.push(self.parse_impl_method()?);
        }
        Ok(ImplBlock {
            module: String::new(),
            type_params,
            trait_name,
            trait_span,
            target,
            target_span,
            methods,
        })
    }

    fn parse_impl_method(&mut self) -> Result<ImplMethod, Diagnostic> {
        self.expect(&TokenKind::Fn)?;
        let (name, name_span) = self.expect_ident()?;
        let lifetime_params = self.parse_method_generics()?;
        let (receiver, params) = self.parse_method_parameters()?;
        let ret = if self.eat(&TokenKind::Arrow).is_some() {
            Some(self.parse_type()?)
        } else {
            None
        };
        let body = self.parse_block()?;
        Ok(ImplMethod {
            name,
            name_span,
            lifetime_params,
            receiver,
            params,
            ret,
            body,
        })
    }

    /// Parses `(self | &self | &mut self, params...)` or `(params...)` for
    /// associated functions without a receiver.
    fn parse_method_parameters(&mut self) -> Result<(Option<Receiver>, Vec<Param>), Diagnostic> {
        self.expect(&TokenKind::LParen)?;
        let mut receiver = None;
        let mut params = Vec::new();
        let mut first = true;
        loop {
            if self.eat(&TokenKind::RParen).is_some() {
                break;
            }
            if !first {
                self.expect(&TokenKind::Comma)?;
                if self.eat(&TokenKind::RParen).is_some() {
                    break;
                }
            }
            if first && same_tag(self.kind(), &TokenKind::Amp) {
                self.advance();
                let mutable = self.eat(&TokenKind::Mut).is_some();
                let (name, span) = self.expect_ident()?;
                if name != "self" {
                    return Err(Diagnostic::new("expected `self` after `&`", span));
                }
                receiver = Some(if mutable {
                    Receiver::Mutable
                } else {
                    Receiver::Shared
                });
            } else if first && matches!(self.kind(), TokenKind::Ident(name) if name == "self") {
                self.advance();
                receiver = Some(Receiver::Value);
            } else {
                let (param_name, param_span) = self.expect_ident()?;
                self.expect(&TokenKind::Colon)?;
                let ty = self.parse_type()?;
                params.push(Param {
                    name: param_name,
                    name_span: param_span,
                    ty,
                });
            }
            first = false;
        }
        Ok((receiver, params))
    }

    fn parse_item(&mut self) -> Result<Item, Diagnostic> {
        let kind = if self.eat(&TokenKind::Const).is_some() {
            if same_tag(self.kind(), &TokenKind::Mut) {
                return Err(self.unexpected("expected an identifier (`const` cannot be `mut`)"));
            }
            ItemKind::Const
        } else {
            self.expect(&TokenKind::Static)?;
            if self.eat(&TokenKind::Mut).is_some() {
                ItemKind::StaticMut
            } else {
                ItemKind::Static
            }
        };
        let (name, name_span) = self.expect_ident()?;
        if same_tag(self.kind(), &TokenKind::Lt) {
            return Err(Diagnostic::new(
                "`const` and `static` items cannot be generic",
                name_span,
            ));
        }
        self.expect(&TokenKind::Colon)?;
        let ty = self.parse_type()?;
        self.expect(&TokenKind::Eq)?;
        let init = self.parse_expr()?;
        self.expect(&TokenKind::Semicolon)?;
        Ok(Item {
            kind,
            module: String::new(),
            public: false,
            name,
            name_span,
            ty,
            init,
        })
    }

    fn parse_function(&mut self) -> Result<FnDef, Diagnostic> {
        self.expect(&TokenKind::Fn)?;
        let (name, name_span) = self.expect_ident()?;
        let (lifetime_params, type_params) = self.parse_function_generics()?;
        self.expect(&TokenKind::LParen)?;
        let mut params = Vec::new();
        loop {
            if self.eat(&TokenKind::RParen).is_some() {
                break;
            }
            if !params.is_empty() {
                self.expect(&TokenKind::Comma)?;
                if self.eat(&TokenKind::RParen).is_some() {
                    break;
                }
            }
            let (param_name, param_span) = self.expect_ident()?;
            self.expect(&TokenKind::Colon)?;
            let ty = self.parse_type()?;
            params.push(Param {
                name: param_name,
                name_span: param_span,
                ty,
            });
        }
        let ret = if self.eat(&TokenKind::Arrow).is_some() {
            Some(self.parse_type()?)
        } else {
            None
        };
        let body = self.parse_block()?;
        Ok(FnDef {
            module: String::new(),
            public: false,
            type_params,
            lifetime_params,
            name,
            name_span,
            params,
            ret,
            body,
        })
    }

    fn parse_type(&mut self) -> Result<TypeExpr, Diagnostic> {
        match self.kind().clone() {
            TokenKind::Ident(_) => {
                let (path, span) = self.parse_path_string()?;
                if same_tag(self.kind(), &TokenKind::Lt) {
                    self.advance();
                    let (lifetimes, arguments, end) = self.parse_generic_argument_list()?;
                    Ok(TypeExpr {
                        kind: TypeExprKind::Generic {
                            path,
                            lifetimes,
                            arguments,
                        },
                        span: span.cover(end),
                    })
                } else {
                    Ok(TypeExpr::named(&path, span))
                }
            }
            TokenKind::LParen => {
                let start = self.span();
                self.advance();
                let end = self.expect(&TokenKind::RParen)?.span;
                Ok(TypeExpr::named("()", start.cover(end)))
            }
            TokenKind::Bang => {
                let span = self.span();
                self.advance();
                Ok(TypeExpr::named("!", span))
            }
            TokenKind::LBracket => {
                let start = self.span();
                self.advance();
                let element = self.parse_type()?;
                self.expect(&TokenKind::Semicolon)?;
                let length = match self.kind().clone() {
                    TokenKind::Int(value) => {
                        self.advance();
                        value
                    }
                    _ => return Err(self.unexpected("expected an array length integer")),
                };
                let end = self.expect(&TokenKind::RBracket)?.span;
                Ok(TypeExpr {
                    kind: TypeExprKind::Array {
                        element: Box::new(element),
                        length,
                    },
                    span: start.cover(end),
                })
            }
            TokenKind::Amp => {
                let start = self.span();
                self.advance();
                let lifetime = if let TokenKind::Lifetime(name) = self.kind().clone() {
                    self.advance();
                    Some(name)
                } else {
                    None
                };
                let mutable = self.eat(&TokenKind::Mut).is_some();
                if self.eat(&TokenKind::Dyn).is_some() {
                    let (path, end) = self.parse_path_string()?;
                    return Ok(TypeExpr {
                        kind: TypeExprKind::DynRef {
                            mutable,
                            lifetime,
                            path,
                        },
                        span: start.cover(end),
                    });
                }
                if let Some(bracket) = self.eat(&TokenKind::LBracket) {
                    let element = self.parse_type()?;
                    // `&[T; N]` is a reference to a fixed-size array; `&[T]`
                    // is a slice. The `;` after the element type decides.
                    if self.eat(&TokenKind::Semicolon).is_some() {
                        let length = match self.kind().clone() {
                            TokenKind::Int(value) => {
                                self.advance();
                                value
                            }
                            _ => {
                                return Err(self.unexpected("expected an array length integer"));
                            }
                        };
                        let end = self.expect(&TokenKind::RBracket)?.span;
                        let array = TypeExpr {
                            kind: TypeExprKind::Array {
                                element: Box::new(element),
                                length,
                            },
                            span: bracket.span.cover(end),
                        };
                        return Ok(TypeExpr {
                            kind: TypeExprKind::Ref {
                                mutable,
                                lifetime: lifetime.clone(),
                                inner: Box::new(array),
                            },
                            span: start.cover(end),
                        });
                    }
                    let end = self.expect(&TokenKind::RBracket)?.span;
                    Ok(TypeExpr {
                        kind: TypeExprKind::Slice {
                            mutable,
                            lifetime,
                            element: Box::new(element),
                        },
                        span: start.cover(end),
                    })
                } else {
                    let inner = self.parse_type()?;
                    let span = start.cover(inner.span);
                    Ok(TypeExpr {
                        kind: TypeExprKind::Ref {
                            mutable,
                            lifetime,
                            inner: Box::new(inner),
                        },
                        span,
                    })
                }
            }
            TokenKind::Dyn => Err(Diagnostic::new(
                "trait objects must be written `&dyn Trait` or `&mut dyn Trait`",
                self.span(),
            )),
            _ => Err(self.unexpected("expected a type")),
        }
    }

    fn parse_block(&mut self) -> Result<Block, Diagnostic> {
        let start = self.span();
        self.expect(&TokenKind::LBrace)?;
        let mut statements = Vec::new();
        let end = loop {
            if let Some(token) = self.eat(&TokenKind::RBrace) {
                break token.span;
            }
            statements.push(self.parse_statement()?);
        };
        Ok(Block {
            statements,
            span: start.cover(end),
        })
    }

    fn parse_statement(&mut self) -> Result<Stmt, Diagnostic> {
        match self.kind().clone() {
            TokenKind::Let => {
                self.advance();
                let mutable = self.eat(&TokenKind::Mut).is_some();
                let (name, name_span) = self.expect_ident()?;
                let ty = if self.eat(&TokenKind::Colon).is_some() {
                    Some(self.parse_type()?)
                } else {
                    None
                };
                self.expect(&TokenKind::Eq)?;
                let init = self.parse_expr()?;
                self.expect(&TokenKind::Semicolon)?;
                Ok(Stmt::Let {
                    name,
                    name_span,
                    mutable,
                    ty,
                    init,
                })
            }
            TokenKind::If => self.parse_if(),
            TokenKind::While => self.parse_while(),
            TokenKind::For => self.parse_for(),
            TokenKind::Loop => {
                self.advance();
                let body = self.parse_block()?;
                self.eat(&TokenKind::Semicolon);
                Ok(Stmt::Loop { body })
            }
            TokenKind::Break => {
                let start = self.span();
                self.advance();
                let end = self.expect(&TokenKind::Semicolon)?.span;
                Ok(Stmt::Break {
                    span: start.cover(end),
                })
            }
            TokenKind::Continue => {
                let start = self.span();
                self.advance();
                let end = self.expect(&TokenKind::Semicolon)?.span;
                Ok(Stmt::Continue {
                    span: start.cover(end),
                })
            }
            TokenKind::Return => {
                let start = self.span();
                self.advance();
                let value = if same_tag(self.kind(), &TokenKind::Semicolon) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                let end = self.expect(&TokenKind::Semicolon)?.span;
                Ok(Stmt::Return {
                    value,
                    span: start.cover(end),
                })
            }
            _ => {
                let expr = self.parse_expr()?;
                if self.eat(&TokenKind::Eq).is_some() {
                    // Assignment target is validated by the checker to be a
                    // place: a variable or a field-access chain.
                    let value = self.parse_expr()?;
                    self.expect(&TokenKind::Semicolon)?;
                    Ok(Stmt::Assign {
                        target: expr,
                        value,
                    })
                } else {
                    self.expect(&TokenKind::Semicolon)?;
                    Ok(Stmt::Expr { expr })
                }
            }
        }
    }

    /// Parses an `if`/`while` condition, where an unparenthesized `{` opens
    /// the loop/if body rather than a struct literal.
    fn parse_condition(&mut self) -> Result<Expr, Diagnostic> {
        let saved = self.struct_literals_allowed;
        self.struct_literals_allowed = false;
        let condition = self.parse_expr();
        self.struct_literals_allowed = saved;
        condition
    }

    fn parse_if(&mut self) -> Result<Stmt, Diagnostic> {
        self.expect(&TokenKind::If)?;
        if self.eat(&TokenKind::Let).is_some() {
            let pattern = self.parse_pattern()?;
            self.expect(&TokenKind::Eq)?;
            let scrutinee = self.parse_condition()?;
            let then_block = self.parse_block()?;
            let else_block = self.parse_else_block()?;
            self.eat(&TokenKind::Semicolon);
            return Ok(Stmt::IfLet {
                pattern,
                scrutinee,
                then_block,
                else_block,
            });
        }
        let condition = self.parse_condition()?;
        let then_block = self.parse_block()?;
        let else_block = self.parse_else_block()?;
        self.eat(&TokenKind::Semicolon);
        Ok(Stmt::If {
            condition,
            then_block,
            else_block,
        })
    }

    fn parse_while(&mut self) -> Result<Stmt, Diagnostic> {
        self.expect(&TokenKind::While)?;
        if self.eat(&TokenKind::Let).is_some() {
            let pattern = self.parse_pattern()?;
            self.expect(&TokenKind::Eq)?;
            let scrutinee = self.parse_condition()?;
            let body = self.parse_block()?;
            self.eat(&TokenKind::Semicolon);
            return Ok(Stmt::WhileLet {
                pattern,
                scrutinee,
                body,
            });
        }
        let condition = self.parse_condition()?;
        let body = self.parse_block()?;
        self.eat(&TokenKind::Semicolon);
        Ok(Stmt::While { condition, body })
    }

    fn parse_for(&mut self) -> Result<Stmt, Diagnostic> {
        self.expect(&TokenKind::For)?;
        let (name, _name_span) = self.expect_ident()?;
        self.expect(&TokenKind::In)?;
        let saved = self.struct_literals_allowed;
        self.struct_literals_allowed = false;
        let start = self.parse_expr();
        self.struct_literals_allowed = saved;
        let start = start?;
        let inclusive = if self.eat(&TokenKind::DotDot).is_some() {
            false
        } else if self.eat(&TokenKind::DotDotEq).is_some() {
            true
        } else {
            return Err(self.unexpected("expected `..` or `..=` in `for` range"));
        };
        let saved = self.struct_literals_allowed;
        self.struct_literals_allowed = false;
        let end = self.parse_expr();
        self.struct_literals_allowed = saved;
        let end = end?;
        let body = self.parse_block()?;
        self.eat(&TokenKind::Semicolon);
        Ok(Stmt::For {
            name,
            start,
            end,
            inclusive,
            body,
        })
    }

    fn parse_else_block(&mut self) -> Result<Option<Block>, Diagnostic> {
        if self.eat(&TokenKind::Else).is_none() {
            return Ok(None);
        }
        if same_tag(self.kind(), &TokenKind::If) {
            // `else if` is sugar for `else { if ... }`.
            let span = self.span();
            let nested = self.parse_if()?;
            Ok(Some(Block {
                statements: alloc::vec![nested],
                span,
            }))
        } else {
            Ok(Some(self.parse_block()?))
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, Diagnostic> {
        self.parse_binary(0)
    }

    fn parse_binary(&mut self, minimum_precedence: u8) -> Result<Expr, Diagnostic> {
        let mut lhs = self.parse_cast()?;
        while let Some((op, precedence)) = binary_operator(self.kind()) {
            if precedence < minimum_precedence {
                break;
            }
            self.advance();
            let rhs = self.parse_binary(precedence + 1)?;
            let span = lhs.span.cover(rhs.span);
            lhs = Expr::new(
                ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            );
        }
        Ok(lhs)
    }

    /// `as` binds tighter than binary operators and looser than unary ones,
    /// matching Rust (`-x as u8` is `(-x) as u8`).
    fn parse_cast(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_unary()?;
        while self.eat(&TokenKind::As).is_some() {
            let target = self.parse_type()?;
            let span = expr.span.cover(target.span);
            expr = Expr::new(
                ExprKind::Cast {
                    expr: Box::new(expr),
                    target,
                },
                span,
            );
        }
        Ok(expr)
    }

    fn parse_unary(&mut self) -> Result<Expr, Diagnostic> {
        let start = self.span();
        if same_tag(self.kind(), &TokenKind::Star) {
            self.advance();
            let operand = self.parse_unary()?;
            let span = start.cover(operand.span);
            return Ok(Expr::new(
                ExprKind::Deref {
                    expr: Box::new(operand),
                },
                span,
            ));
        }
        if same_tag(self.kind(), &TokenKind::Amp) {
            self.advance();
            let mutable = self.eat(&TokenKind::Mut).is_some();
            let operand = self.parse_unary()?;
            let span = start.cover(operand.span);
            return Ok(Expr::new(
                ExprKind::Ref {
                    mutable,
                    expr: Box::new(operand),
                },
                span,
            ));
        }
        let op = match self.kind() {
            TokenKind::Minus => Some(UnaryOp::Neg),
            TokenKind::Bang => Some(UnaryOp::Not),
            _ => None,
        };
        if let Some(op) = op {
            self.advance();
            let operand = self.parse_unary()?;
            let span = start.cover(operand.span);
            return Ok(Expr::new(
                ExprKind::Unary {
                    op,
                    operand: Box::new(operand),
                },
                span,
            ));
        }
        self.parse_postfix()
    }

    /// Field access binds tighter than unary operators: `-p.x` is `-(p.x)`.
    fn parse_postfix(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.eat(&TokenKind::Dot).is_some() {
                let (field, field_span) = self.expect_ident()?;
                if self.eat(&TokenKind::LParen).is_some() {
                    let (args, end) = self.parse_argument_list()?;
                    let span = expr.span.cover(end);
                    expr = Expr::new(
                        ExprKind::MethodCall {
                            receiver: Box::new(expr),
                            method: field,
                            method_span: field_span,
                            args,
                        },
                        span,
                    );
                } else {
                    let span = expr.span.cover(field_span);
                    expr = Expr::new(
                        ExprKind::Field {
                            base: Box::new(expr),
                            field,
                            field_span,
                        },
                        span,
                    );
                }
            } else if self.eat(&TokenKind::LBracket).is_some() {
                let index = self.parse_expr()?;
                let end = self.expect(&TokenKind::RBracket)?.span;
                let span = expr.span.cover(end);
                expr = Expr::new(
                    ExprKind::Index {
                        base: Box::new(expr),
                        index: Box::new(index),
                    },
                    span,
                );
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, Diagnostic> {
        let start = self.span();
        match self.kind().clone() {
            TokenKind::Int(value) => {
                self.advance();
                Ok(Expr::new(ExprKind::Int(value), start))
            }
            TokenKind::True | TokenKind::False => {
                let value = matches!(self.kind(), TokenKind::True);
                self.advance();
                Ok(Expr::new(ExprKind::Bool(value), start))
            }
            TokenKind::Str(value) => {
                self.advance();
                Ok(Expr::new(ExprKind::Str(value), start))
            }
            TokenKind::Ident(_) => {
                let (path, path_span) = self.parse_path_string()?;
                if self.eat(&TokenKind::LParen).is_some() {
                    let (args, end) = self.parse_argument_list()?;
                    Ok(Expr::new(
                        ExprKind::Call { callee: path, args },
                        start.cover(end),
                    ))
                } else if self.struct_literals_allowed && same_tag(self.kind(), &TokenKind::LBrace)
                {
                    self.advance();
                    let mut fields = Vec::new();
                    let end = loop {
                        if let Some(token) = self.eat(&TokenKind::RBrace) {
                            break token.span;
                        }
                        let (field_name, field_span) = self.expect_ident()?;
                        let value = if same_tag(self.kind(), &TokenKind::Colon) {
                            self.advance();
                            self.parse_expr()?
                        } else if same_tag(self.kind(), &TokenKind::Comma)
                            || same_tag(self.kind(), &TokenKind::RBrace)
                        {
                            // Field shorthand: `Point { x, y }` means
                            // `Point { x: x, y: y }`.
                            Expr::new(ExprKind::Var(field_name.clone()), field_span)
                        } else {
                            return Err(self.unexpected("expected `:` or `,`"));
                        };
                        fields.push(FieldInit {
                            name: field_name,
                            name_span: field_span,
                            value,
                        });
                        if self.eat(&TokenKind::Comma).is_some() {
                            continue;
                        }
                        break self.expect(&TokenKind::RBrace)?.span;
                    };
                    Ok(Expr::new(
                        ExprKind::StructLiteral {
                            name: path,
                            name_span: path_span,
                            fields,
                        },
                        start.cover(end),
                    ))
                } else {
                    Ok(Expr::new(ExprKind::Var(path), start))
                }
            }
            TokenKind::Match => self.parse_match(),
            TokenKind::LBracket => {
                let start = self.span();
                self.advance();
                let saved = self.struct_literals_allowed;
                self.struct_literals_allowed = true;
                let result = self.parse_array_elements(start);
                self.struct_literals_allowed = saved;
                result
            }
            TokenKind::LParen => {
                self.advance();
                let saved = self.struct_literals_allowed;
                self.struct_literals_allowed = true;
                let inner = self.parse_expr();
                self.struct_literals_allowed = saved;
                let inner = inner?;
                self.expect(&TokenKind::RParen)?;
                Ok(inner)
            }
            _ => Err(self.unexpected("expected an expression")),
        }
    }

    /// Parses the contents of an array literal after the opening `[`:
    /// `[e1, e2, ...]` or `[value; N]`.
    fn parse_array_elements(&mut self, start: Span) -> Result<Expr, Diagnostic> {
        if same_tag(self.kind(), &TokenKind::RBracket) {
            return Err(Diagnostic::new(
                "array literals need at least one element",
                start.cover(self.span()),
            ));
        }
        let first = self.parse_expr()?;
        if self.eat(&TokenKind::Semicolon).is_some() {
            let (count, count_span) = match self.kind().clone() {
                TokenKind::Int(value) => {
                    let span = self.span();
                    self.advance();
                    (value, span)
                }
                _ => return Err(self.unexpected("expected an array length integer")),
            };
            let end = self.expect(&TokenKind::RBracket)?.span;
            return Ok(Expr::new(
                ExprKind::ArrayRepeat {
                    value: Box::new(first),
                    count,
                    count_span,
                },
                start.cover(end),
            ));
        }
        let mut elements = Vec::new();
        elements.push(first);
        while self.eat(&TokenKind::Comma).is_some() {
            if same_tag(self.kind(), &TokenKind::RBracket) {
                break;
            }
            elements.push(self.parse_expr()?);
        }
        let end = self.expect(&TokenKind::RBracket)?.span;
        Ok(Expr::new(
            ExprKind::ArrayLiteral { elements },
            start.cover(end),
        ))
    }

    /// Parses the argument list after an already-consumed `(`.
    fn parse_argument_list(&mut self) -> Result<(Vec<Expr>, Span), Diagnostic> {
        let saved = self.struct_literals_allowed;
        self.struct_literals_allowed = true;
        let mut args = Vec::new();
        let result = loop {
            if let Some(token) = self.eat(&TokenKind::RParen) {
                break Ok((args, token.span));
            }
            if !args.is_empty() {
                if let Err(error) = self.expect(&TokenKind::Comma) {
                    break Err(error);
                }
                if let Some(token) = self.eat(&TokenKind::RParen) {
                    break Ok((args, token.span));
                }
            }
            match self.parse_expr() {
                Ok(argument) => args.push(argument),
                Err(error) => break Err(error),
            }
        };
        self.struct_literals_allowed = saved;
        result
    }

    fn parse_match(&mut self) -> Result<Expr, Diagnostic> {
        let start = self.span();
        self.expect(&TokenKind::Match)?;
        let scrutinee = self.parse_condition()?;
        self.expect(&TokenKind::LBrace)?;
        let mut arms = Vec::new();
        let end = loop {
            if let Some(token) = self.eat(&TokenKind::RBrace) {
                break token.span;
            }
            let pattern = self.parse_pattern()?;
            self.expect(&TokenKind::FatArrow)?;
            let body = if same_tag(self.kind(), &TokenKind::LBrace) {
                MatchBody::Block(self.parse_block()?)
            } else {
                let saved = self.struct_literals_allowed;
                self.struct_literals_allowed = true;
                let expr = self.parse_expr();
                self.struct_literals_allowed = saved;
                MatchBody::Expr(expr?)
            };
            arms.push(MatchArm { pattern, body });
            if self.eat(&TokenKind::Comma).is_some() {
                continue;
            }
            if let Some(token) = self.eat(&TokenKind::RBrace) {
                break token.span;
            }
            if matches!(arms.last().map(|arm| &arm.body), Some(MatchBody::Block(_))) {
                // Block arms do not need a trailing comma in Rust.
                continue;
            }
            return Err(self.unexpected("expected `,` or `}` after match arm"));
        };
        Ok(Expr::new(
            ExprKind::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
            start.cover(end),
        ))
    }

    fn parse_pattern(&mut self) -> Result<Pattern, Diagnostic> {
        let start = self.span();
        match self.kind().clone() {
            TokenKind::Ident(name) if name == "_" => {
                self.advance();
                Ok(Pattern::Wildcard)
            }
            TokenKind::True | TokenKind::False => {
                let value = matches!(self.kind(), TokenKind::True);
                self.advance();
                Ok(Pattern::Bool { value, span: start })
            }
            TokenKind::Int(value) => {
                self.advance();
                Ok(Pattern::Int {
                    value,
                    negated: false,
                    span: start,
                })
            }
            TokenKind::Minus => {
                self.advance();
                match self.kind().clone() {
                    TokenKind::Int(value) => {
                        let end = self.span();
                        self.advance();
                        Ok(Pattern::Int {
                            value,
                            negated: true,
                            span: start.cover(end),
                        })
                    }
                    _ => Err(self.unexpected("expected an integer literal after `-`")),
                }
            }
            TokenKind::LBracket => {
                self.advance();
                let mut elements = Vec::new();
                loop {
                    if let Some(token) = self.eat(&TokenKind::RBracket) {
                        return Ok(Pattern::Array {
                            elements,
                            span: start.cover(token.span),
                        });
                    }
                    if !elements.is_empty() {
                        self.expect(&TokenKind::Comma)?;
                        if let Some(token) = self.eat(&TokenKind::RBracket) {
                            return Ok(Pattern::Array {
                                elements,
                                span: start.cover(token.span),
                            });
                        }
                    }
                    elements.push(self.parse_pattern()?);
                }
            }
            TokenKind::Ident(_) => {
                let (path, path_span) = self.parse_path_string()?;
                if path == "_" {
                    return Ok(Pattern::Wildcard);
                }
                if self.eat(&TokenKind::LParen).is_some() {
                    let Some((enum_name, variant)) = path.rsplit_once("::") else {
                        return Err(Diagnostic::new(
                            format!(
                                "enum patterns require an enum path like `Option::Some(...)`, found `{path}`"
                            ),
                            path_span,
                        ));
                    };
                    let enum_name = String::from(enum_name);
                    let variant = String::from(variant);
                    let mut args = Vec::new();
                    let end = loop {
                        if let Some(token) = self.eat(&TokenKind::RParen) {
                            break token.span;
                        }
                        if !args.is_empty() {
                            self.expect(&TokenKind::Comma)?;
                            if let Some(token) = self.eat(&TokenKind::RParen) {
                                break token.span;
                            }
                        }
                        args.push(self.parse_pattern()?);
                    };
                    Ok(Pattern::Enum {
                        enum_name,
                        enum_span: path_span,
                        variant,
                        variant_span: path_span,
                        args,
                        span: start.cover(end),
                    })
                } else if self.eat(&TokenKind::LBrace).is_some() {
                    let mut fields = Vec::new();
                    let end = loop {
                        if let Some(token) = self.eat(&TokenKind::RBrace) {
                            break token.span;
                        }
                        let (field_name, field_span) = self.expect_ident()?;
                        let pattern = if self.eat(&TokenKind::Colon).is_some() {
                            self.parse_pattern()?
                        } else if field_name == "_" {
                            Pattern::Wildcard
                        } else {
                            Pattern::Binding {
                                name: field_name.clone(),
                                span: field_span,
                            }
                        };
                        fields.push(StructPatternField {
                            name: field_name,
                            name_span: field_span,
                            pattern,
                        });
                        if self.eat(&TokenKind::Comma).is_some() {
                            continue;
                        }
                        break self.expect(&TokenKind::RBrace)?.span;
                    };
                    Ok(Pattern::Struct {
                        name: path,
                        name_span: path_span,
                        fields,
                        span: start.cover(end),
                    })
                } else if let Some((enum_name, variant)) = path.rsplit_once("::") {
                    Ok(Pattern::Enum {
                        enum_name: String::from(enum_name),
                        enum_span: path_span,
                        variant: String::from(variant),
                        variant_span: path_span,
                        args: Vec::new(),
                        span: start.cover(path_span),
                    })
                } else {
                    Ok(Pattern::Binding {
                        name: path,
                        span: start.cover(path_span),
                    })
                }
            }
            _ => Err(self.unexpected("expected a pattern")),
        }
    }
}

fn binary_operator(kind: &TokenKind) -> Option<(BinOp, u8)> {
    let (op, precedence) = match kind {
        TokenKind::PipePipe => (BinOp::Or, 0),
        TokenKind::AmpAmp => (BinOp::And, 1),
        TokenKind::EqEq => (BinOp::Eq, 2),
        TokenKind::NotEq => (BinOp::Ne, 2),
        TokenKind::Lt => (BinOp::Lt, 2),
        TokenKind::Le => (BinOp::Le, 2),
        TokenKind::Gt => (BinOp::Gt, 2),
        TokenKind::Ge => (BinOp::Ge, 2),
        TokenKind::Pipe => (BinOp::BitOr, 3),
        TokenKind::Caret => (BinOp::BitXor, 4),
        TokenKind::Amp => (BinOp::BitAnd, 5),
        TokenKind::Shl => (BinOp::Shl, 6),
        TokenKind::Shr => (BinOp::Shr, 6),
        TokenKind::Plus => (BinOp::Add, 7),
        TokenKind::Minus => (BinOp::Sub, 7),
        TokenKind::Star => (BinOp::Mul, 8),
        TokenKind::Slash => (BinOp::Div, 8),
        TokenKind::Percent => (BinOp::Rem, 8),
        _ => return None,
    };
    Some((op, precedence))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::Stmt;
    use crate::types::ItemKind;

    fn parse(source: &str) -> Program {
        parse_source(source).expect("source parses")
    }

    fn named_type(ty: Option<&TypeExpr>) -> &str {
        match &ty.expect("type").kind {
            TypeExprKind::Named(name) => name,
            _ => panic!("expected a named type"),
        }
    }

    #[test]
    fn parses_function_with_params_and_return_type() {
        let program = parse("fn add(a: i64, b: i64) -> i64 { return a + b; }");
        assert_eq!(program.functions.len(), 1);
        let function = &program.functions[0];
        assert_eq!(function.name, "add");
        assert_eq!(function.params.len(), 2);
        assert_eq!(named_type(function.ret.as_ref()), "i64");
        assert_eq!(function.body.statements.len(), 1);
    }

    #[test]
    fn parses_const_and_static_items() {
        let program = parse(
            "const LIMIT: u8 = 10; static MAGIC: i64 = 0x5a; static mut COUNTER: u64 = 0; fn main() {}",
        );
        assert_eq!(program.items.len(), 3);
        assert_eq!(program.items[0].kind, ItemKind::Const);
        assert_eq!(program.items[0].name, "LIMIT");
        assert_eq!(program.items[1].kind, ItemKind::Static);
        assert_eq!(program.items[2].kind, ItemKind::StaticMut);
        assert_eq!(program.items[2].name, "COUNTER");
        assert_eq!(program.functions.len(), 1);
    }

    #[test]
    fn rejects_mut_const() {
        let error = parse_source("const mut X: i64 = 1;")
            .err()
            .expect("parse fails");
        assert!(error.message.contains("cannot be `mut`"));
    }

    #[test]
    fn parses_multiple_functions_and_trailing_commas() {
        let program = parse("fn a(x: i64,) {} fn b() -> () {} fn c() -> ! { }");
        assert_eq!(program.functions.len(), 3);
        assert_eq!(named_type(program.functions[1].ret.as_ref()), "()");
        assert_eq!(named_type(program.functions[2].ret.as_ref()), "!");
    }

    #[test]
    fn multiplication_binds_tighter_than_addition() {
        let program = parse("fn main() { let x = 1 + 2 * 3; }");
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected let");
        };
        let ExprKind::Binary { op, rhs, .. } = &init.kind else {
            panic!("expected binary");
        };
        assert_eq!(*op, BinOp::Add);
        let ExprKind::Binary { op, .. } = &rhs.kind else {
            panic!("expected nested binary");
        };
        assert_eq!(*op, BinOp::Mul);
    }

    #[test]
    fn casts_bind_tighter_than_binary_and_looser_than_unary() {
        // `a as u8 + 1` is `(a as u8) + 1`
        let program = parse("fn main() { let x = a as u8 + 1; }");
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected let");
        };
        let ExprKind::Binary { op, lhs, .. } = &init.kind else {
            panic!("expected binary");
        };
        assert_eq!(*op, BinOp::Add);
        assert!(matches!(lhs.kind, ExprKind::Cast { .. }));

        // `-a as u8` is `(-a) as u8`
        let program = parse("fn main() { let x = -a as u8; }");
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected let");
        };
        let ExprKind::Cast { expr, .. } = &init.kind else {
            panic!("expected cast");
        };
        assert!(matches!(expr.kind, ExprKind::Unary { .. }));
    }

    #[test]
    fn parses_else_if_chains() {
        let program = parse(
            "fn main() -> i64 { if a { return 1; } else if b { return 2; } else { return 3; } }",
        );
        let Stmt::If { else_block, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected if");
        };
        let else_block = else_block.as_ref().expect("else block");
        assert_eq!(else_block.statements.len(), 1);
        assert!(matches!(else_block.statements[0], Stmt::If { .. }));
    }

    #[test]
    fn parses_loop_break_and_continue() {
        let program = parse("fn main() { loop { if a { break; } continue; } }");
        let Stmt::Loop { body } = &program.functions[0].body.statements[0] else {
            panic!("expected loop");
        };
        let Stmt::If { then_block, .. } = &body.statements[0] else {
            panic!("expected if");
        };
        assert!(matches!(then_block.statements[0], Stmt::Break { .. }));
        assert!(matches!(body.statements[1], Stmt::Continue { .. }));
    }

    #[test]
    fn comparison_binds_looser_than_arithmetic_but_tighter_than_and() {
        let program = parse("fn main() { let x = a && 1 + 2 < 3 || b; }");
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected let");
        };
        let ExprKind::Binary { op, lhs, .. } = &init.kind else {
            panic!("expected binary");
        };
        assert_eq!(*op, BinOp::Or);
        let ExprKind::Binary { op, .. } = &lhs.kind else {
            panic!("expected binary");
        };
        assert_eq!(*op, BinOp::And);
    }

    #[test]
    fn parses_control_flow_statements() {
        let program =
            parse("fn main() { if true { } else { } while false { } let mut x = 1; x = x + 1; }");
        let statements = &program.functions[0].body.statements;
        assert!(matches!(statements[0], Stmt::If { .. }));
        assert!(matches!(statements[1], Stmt::While { .. }));
        assert!(matches!(statements[2], Stmt::Let { mutable: true, .. }));
        assert!(matches!(statements[3], Stmt::Assign { .. }));
    }

    #[test]
    fn parses_empty_return() {
        let program = parse("fn main() { return; }");
        let Stmt::Return { value, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected return");
        };
        assert!(value.is_none());
    }

    #[test]
    fn parses_calls_with_nested_arguments() {
        let program = parse("fn main() { f(1, g(2, 3), h()); }");
        let Stmt::Expr { expr } = &program.functions[0].body.statements[0] else {
            panic!("expected expression statement");
        };
        let ExprKind::Call { args, .. } = &expr.kind else {
            panic!("expected call");
        };
        assert_eq!(args.len(), 3);
    }

    #[test]
    fn rejects_missing_semicolon() {
        let error = parse_source("fn main() { let x = 1 }")
            .err()
            .expect("parse fails");
        assert!(error.message.contains("expected `;`"));
    }

    #[test]
    fn rejects_unclosed_block() {
        let error = parse_source("fn main() {").err().expect("parse fails");
        assert!(error.message.contains("expected an expression"));
    }

    #[test]
    fn rejects_assignment_as_expression() {
        let error = parse_source("fn main() { let x = (y = 1); }")
            .err()
            .expect("parse fails");
        assert!(error.message.contains("expected `)`"));
    }

    #[test]
    fn rejects_unknown_top_level_item() {
        let error = parse_source("type Alias = i64;")
            .err()
            .expect("parse fails");
        assert!(error.message.contains(
            "expected `struct`, `enum`, `trait`, `impl`, `fn`, `const`, `static`, `mod`, or `use`"
        ));
    }

    #[test]
    fn parses_struct_definitions_with_trailing_commas() {
        let program =
            parse("struct Point { x: i64, y: i64, } struct Label { text: str } fn main() {}");
        assert_eq!(program.structs.len(), 2);
        assert_eq!(program.structs[0].name, "Point");
        assert_eq!(program.structs[0].fields.len(), 2);
        assert_eq!(program.structs[1].fields[0].name, "text");
    }

    #[test]
    fn parses_struct_literals_and_field_access() {
        let program = parse("fn main() { let p = Point { x: 1, y: 2 }; let q = p.x + p.y; }");
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected let");
        };
        let ExprKind::StructLiteral { name, fields, .. } = &init.kind else {
            panic!("expected struct literal");
        };
        assert_eq!(name, "Point");
        assert_eq!(fields.len(), 2);
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[1] else {
            panic!("expected let");
        };
        assert!(matches!(init.kind, ExprKind::Binary { .. }));
    }

    #[test]
    fn field_access_binds_tighter_than_unary() {
        let program = parse("fn main() { let x = -p.x; }");
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected let");
        };
        let ExprKind::Unary { operand, .. } = &init.kind else {
            panic!("expected unary");
        };
        assert!(matches!(operand.kind, ExprKind::Field { .. }));
    }

    #[test]
    fn if_condition_brace_opens_the_body_not_a_struct_literal() {
        let program = parse("fn main() { if flag { let x = 1; } }");
        let Stmt::If {
            condition,
            then_block,
            ..
        } = &program.functions[0].body.statements[0]
        else {
            panic!("expected if");
        };
        assert!(matches!(condition.kind, ExprKind::Var(_)));
        assert_eq!(then_block.statements.len(), 1);
    }

    #[test]
    fn parenthesized_struct_literal_in_condition_is_allowed() {
        parse("fn main() { if (Point { x: 1, y: 2 }).x == 1 { } }");
    }

    #[test]
    fn parses_field_assignment() {
        let program = parse("fn main() { p.x = 5; p.inner.y = 6; }");
        assert!(matches!(
            &program.functions[0].body.statements[0],
            Stmt::Assign { target, .. } if matches!(target.kind, ExprKind::Field { .. })
        ));
    }

    #[test]
    fn parses_method_calls() {
        let program = parse("fn main() { p.push(1); let n = values.len(); }");
        let Stmt::Expr { expr } = &program.functions[0].body.statements[0] else {
            panic!("expected expression statement");
        };
        let ExprKind::MethodCall { method, args, .. } = &expr.kind else {
            panic!("expected method call");
        };
        assert_eq!(method, "push");
        assert_eq!(args.len(), 1);
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[1] else {
            panic!("expected let");
        };
        assert!(matches!(&init.kind, ExprKind::MethodCall { method, .. } if method == "len"));
    }

    #[test]
    fn parses_builtin_len_method() {
        let program = parse("fn main() { let n = values.len(); let m = \"abc\".len(); }");
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected let");
        };
        assert!(matches!(&init.kind, ExprKind::MethodCall { method, .. } if method == "len"));
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[1] else {
            panic!("expected let");
        };
        assert!(matches!(&init.kind, ExprKind::MethodCall { method, .. } if method == "len"));
    }

    #[test]
    fn parses_traits_impls_and_bounds() {
        let program = parse(
            "\
trait Score {
    fn score(self) -> i64;
    fn add(&self, delta: i64) -> i64;
    fn bump(&mut self);
    fn create(value: i64) -> Self;
    fn doubled(self) -> i64 { return self.score() * 2; }
}
struct Point { x: i64 }
impl Score for Point {
    fn score(self) -> i64 { return self.x; }
    fn add(&self, delta: i64) -> i64 { return self.x + delta; }
    fn bump(&mut self) { (*self).x = (*self).x + 1; }
    fn create(value: i64) -> Self { return Point { x: value }; }
}
impl Point {
    fn double(self) -> i64 { return self.x * 2; }
}
fn total<T: Score>(value: T) -> i64 {
    return value.score();
}
",
        );
        assert_eq!(program.traits.len(), 1);
        assert_eq!(program.traits[0].name, "Score");
        assert_eq!(program.traits[0].methods.len(), 5);
        assert_eq!(program.traits[0].methods[0].receiver, Some(Receiver::Value));
        assert_eq!(
            program.traits[0].methods[1].receiver,
            Some(Receiver::Shared)
        );
        assert_eq!(
            program.traits[0].methods[2].receiver,
            Some(Receiver::Mutable)
        );
        assert_eq!(program.traits[0].methods[3].receiver, None);
        assert!(program.traits[0].methods[4].default_body.is_some());
        assert_eq!(program.impls.len(), 2);
        assert_eq!(program.impls[0].trait_name.as_deref(), Some("Score"));
        assert_eq!(program.impls[0].methods.len(), 4);
        assert_eq!(program.impls[0].methods[3].receiver, None);
        assert!(program.impls[1].trait_name.is_none());
        assert_eq!(program.functions[0].type_params.len(), 1);
        assert_eq!(program.functions[0].type_params[0].name, "T");
        assert_eq!(program.functions[0].type_params[0].bounds.len(), 1);
        assert_eq!(program.functions[0].type_params[0].bounds[0].path, "Score");
    }

    #[test]
    fn rejects_invalid_impl_headers() {
        let error = parse_source("pub impl Point { }")
            .err()
            .expect("parse fails");
        assert!(error.message.contains("`pub` is not allowed on `impl`"));
        let error = parse_source("trait Score { fn score(&x: i64) -> i64; }")
            .err()
            .expect("parse fails");
        assert!(error.message.contains("expected `self` after `&`"));
    }

    #[test]
    fn parses_generic_impl_blocks_and_rejects_generic_methods() {
        let program = parse(
            "\
struct Pair<T, U> { first: T, second: U }
trait Score { fn score(self) -> i64; }
impl<T, U> Pair<T, U> { fn first(self) -> T { return self.first; } }
impl<T: Score> Score for Pair<T, T> { fn score(self) -> i64 { return 1; } }
",
        );
        assert_eq!(program.impls.len(), 2);
        assert_eq!(program.impls[0].type_params.len(), 2);
        assert!(program.impls[1].trait_name.is_some());
        assert_eq!(program.impls[1].type_params.len(), 1);
        assert_eq!(program.impls[1].type_params[0].bounds.len(), 1);
        let error = parse_source("struct S { x: i64 } impl S { fn f<T>(self) {} }")
            .err()
            .expect("parse fails");
        assert!(error.message.contains("type parameters on methods"));
        // Lifetime parameters on methods parse; type parameters still fail.
        let program = parse_source(
            "struct S { x: i64 } impl S { fn get<'a>(&self, other: &'a i64) -> &'a i64 { return other; } }",
        )
        .expect("lifetime-parameterized method parses");
        assert_eq!(program.impls[0].methods[0].lifetime_params, ["a"]);
    }

    #[test]
    fn parses_reference_and_slice_types() {
        let program =
            parse("fn f(a: &i64, b: &mut u8, c: &[i64], d: &mut [u8], e: &str, g: &Point) {}");
        let types = &program.functions[0].params;
        assert!(matches!(
            types[0].ty.kind,
            TypeExprKind::Ref { mutable: false, .. }
        ));
        assert!(matches!(
            types[1].ty.kind,
            TypeExprKind::Ref { mutable: true, .. }
        ));
        assert!(matches!(
            types[2].ty.kind,
            TypeExprKind::Slice { mutable: false, .. }
        ));
        assert!(matches!(
            types[3].ty.kind,
            TypeExprKind::Slice { mutable: true, .. }
        ));
        assert!(matches!(
            types[4].ty.kind,
            TypeExprKind::Ref { mutable: false, .. }
        ));
        assert!(matches!(
            types[5].ty.kind,
            TypeExprKind::Ref { mutable: false, .. }
        ));
    }

    #[test]
    fn parses_reference_and_dereference_expressions() {
        let program = parse(
            "fn main() { let a = &x; let b = &mut y; let c = *a; let d = **a; let e = *p.x; }",
        );
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected let");
        };
        assert!(matches!(init.kind, ExprKind::Ref { mutable: false, .. }));
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[1] else {
            panic!("expected let");
        };
        assert!(matches!(init.kind, ExprKind::Ref { mutable: true, .. }));
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[2] else {
            panic!("expected let");
        };
        assert!(matches!(init.kind, ExprKind::Deref { .. }));
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[3] else {
            panic!("expected let");
        };
        let ExprKind::Deref { expr } = &init.kind else {
            panic!("expected outer deref");
        };
        assert!(matches!(expr.kind, ExprKind::Deref { .. }));
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[4] else {
            panic!("expected let");
        };
        let ExprKind::Deref { expr } = &init.kind else {
            panic!("expected deref");
        };
        assert!(matches!(expr.kind, ExprKind::Field { .. }));
    }

    #[test]
    fn parses_array_types() {
        let program = parse("fn f(buffer: [u8; 4]) -> [[i64; 2]; 3] { return x; }");
        let parameter_ty = &program.functions[0].params[0].ty;
        assert!(matches!(
            parameter_ty.kind,
            TypeExprKind::Array { length: 4, .. }
        ));
        let return_ty = program.functions[0].ret.as_ref().unwrap();
        let TypeExprKind::Array { element, length: 3 } = &return_ty.kind else {
            panic!("expected outer array type");
        };
        assert!(matches!(
            element.kind,
            TypeExprKind::Array { length: 2, .. }
        ));
    }

    #[test]
    fn parses_reference_to_array_types() {
        let program = parse("fn f(a: &[i64; 4], b: &mut [u8; 2], c: &[i64]) {}");
        let params = &program.functions[0].params;
        for (param, mutable, length) in [(0, false, 4), (1, true, 2)] {
            let TypeExprKind::Ref {
                mutable: ref_mutable,
                inner,
                ..
            } = &params[param].ty.kind
            else {
                panic!("expected reference type");
            };
            assert_eq!(*ref_mutable, mutable);
            assert!(matches!(
                inner.kind,
                TypeExprKind::Array { length: l, .. } if l == length
            ));
        }
        assert!(matches!(
            params[2].ty.kind,
            TypeExprKind::Slice { mutable: false, .. }
        ));
    }

    #[test]
    fn parses_array_literals_repeat_literals_and_indexing() {
        let program = parse(
            "fn main() { let a = [1, 2, 3]; let b = [0; 4]; let c = a[0] + b[1]; a[2] = c; }",
        );
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected let");
        };
        let ExprKind::ArrayLiteral { elements } = &init.kind else {
            panic!("expected array literal");
        };
        assert_eq!(elements.len(), 3);
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[1] else {
            panic!("expected let");
        };
        assert!(matches!(init.kind, ExprKind::ArrayRepeat { count: 4, .. }));
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[2] else {
            panic!("expected let");
        };
        assert!(matches!(init.kind, ExprKind::Binary { .. }));
        assert!(matches!(
            &program.functions[0].body.statements[3],
            Stmt::Assign { target, .. } if matches!(target.kind, ExprKind::Index { .. })
        ));
    }

    #[test]
    fn parses_trailing_comma_in_array_literal_and_chained_indexing() {
        parse("fn f(a: [[i64; 2]; 2]) -> i64 { return a[0][1]; }");
        parse("fn main() { let a = [1, 2, 3,]; }");
    }

    #[test]
    fn rejects_empty_array_literal() {
        let error = parse_source("fn main() { let a = []; }")
            .err()
            .expect("parse fails");
        assert!(error.message.contains("at least one element"));
    }

    #[test]
    fn parses_modules_use_and_visibility() {
        let program = parse(
            "pub mod outer { use crate::math; pub fn f() -> math::T { } } use outer::f as g;",
        );
        assert_eq!(program.modules.len(), 1);
        assert_eq!(program.modules[0].path, "outer");
        assert!(program.modules[0].public);
        assert_eq!(program.uses.len(), 2);
        assert_eq!(program.uses[0].module, "outer");
        assert_eq!(program.uses[0].alias, "math");
        assert_eq!(program.uses[1].module, "");
        assert_eq!(program.uses[1].alias, "g");
        assert!(program.functions[0].public);
        assert_eq!(program.functions[0].module, "outer");
    }

    #[test]
    fn parses_external_modules_and_rejects_pub_use() {
        let program = parse("mod alpha; pub mod beta; mod outer { mod inner; }");
        assert_eq!(program.modules.len(), 4);
        assert_eq!(program.modules[0].path, "alpha");
        assert!(program.modules[0].external);
        assert!(!program.modules[0].public);
        assert_eq!(program.modules[1].path, "beta");
        assert!(program.modules[1].external);
        assert!(program.modules[1].public);
        assert_eq!(program.modules[2].path, "outer");
        assert!(!program.modules[2].external);
        assert_eq!(program.modules[3].path, "outer::inner");
        assert!(program.modules[3].external);
        let error = parse_source("pub use alpha::f;")
            .err()
            .expect("parse fails");
        assert!(error.message.contains("`pub use` is not supported"));
    }

    #[test]
    fn parses_qualified_types_literals_calls_and_patterns() {
        parse(
            "fn f(p: a::b::Point) -> a::E { let x = a::b::Point { v: p.v }; let e = a::E::V(1); return match e { a::E::V(v) => a::E::None, }; }",
        );
    }

    #[test]
    fn parses_enum_definitions_with_unit_and_payload_variants() {
        let program = parse(
            "enum Option { None, Some(i64), } enum Pair { First(i64, str), Second } fn main() {}",
        );
        assert_eq!(program.enums.len(), 2);
        assert_eq!(program.enums[0].name, "Option");
        assert_eq!(program.enums[0].variants.len(), 2);
        assert_eq!(program.enums[0].variants[0].name, "None");
        assert!(program.enums[0].variants[0].fields.is_empty());
        assert_eq!(program.enums[0].variants[1].fields.len(), 1);
        assert_eq!(program.enums[1].variants[0].fields.len(), 2);
    }

    #[test]
    fn parses_enum_values() {
        let program = parse(
            "enum Option { None, Some(i64) } fn main() { let a = Option::None; let b = Option::Some(1 + 2); }",
        );
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected let");
        };
        assert!(matches!(&init.kind, ExprKind::Var(path) if path == "Option::None"));
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[1] else {
            panic!("expected let");
        };
        let ExprKind::Call { callee, args } = &init.kind else {
            panic!("expected call-shaped path expression");
        };
        assert_eq!(callee, "Option::Some");
        assert_eq!(args.len(), 1);
    }

    #[test]
    fn parses_match_expressions_with_variants_bindings_and_wildcards() {
        let program = parse(
            "enum Option { None, Some(i64) } fn main() -> i64 { return match Option::Some(1) { Option::Some(v) => v, Option::None => 0, }; }",
        );
        let Stmt::Return { value, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected return");
        };
        let Some(scrutinee) = value else {
            panic!("expected a value");
        };
        let ExprKind::Match { scrutinee, arms } = &scrutinee.kind else {
            panic!("expected match");
        };
        assert!(
            matches!(&scrutinee.kind, ExprKind::Call { callee, .. } if callee == "Option::Some")
        );
        assert_eq!(arms.len(), 2);
        assert!(matches!(arms[0].pattern, Pattern::Enum { .. }));
    }

    #[test]
    fn parses_match_with_wildcard_literals_and_block_arms() {
        let program = parse(
            "fn main() { let a = match 2 { 1 => 10, -1 => 20, _ => 30 }; match true { true => { print(\"y\"); } false => { print(\"n\"); } }; }",
        );
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected let");
        };
        let ExprKind::Match { arms, .. } = &init.kind else {
            panic!("expected match");
        };
        assert!(matches!(
            arms[0].pattern,
            Pattern::Int {
                value: 1,
                negated: false,
                ..
            }
        ));
        assert!(matches!(
            arms[1].pattern,
            Pattern::Int {
                value: 1,
                negated: true,
                ..
            }
        ));
        assert!(matches!(arms[2].pattern, Pattern::Wildcard));
        let Stmt::Expr { expr } = &program.functions[0].body.statements[1] else {
            panic!("expected match statement");
        };
        let ExprKind::Match { arms, .. } = &expr.kind else {
            panic!("expected match");
        };
        assert!(matches!(arms[0].body, MatchBody::Block(_)));
        assert!(matches!(
            arms[1].pattern,
            Pattern::Bool { value: false, .. }
        ));
    }

    #[test]
    fn match_scrutinee_brace_opens_arms_but_parenthesized_struct_literal_parses() {
        parse("fn main() { match flag { true => 1, false => 0 }; }");
        parse("fn main() { let v = match (Point { x: 1, y: 2 }).x { 1 => 1, _ => 0 }; }");
    }

    #[test]
    fn parses_binding_and_nested_patterns() {
        let program = parse(
            "enum Inner { Value(i64), Empty } enum Outer { Wrap(Inner), Nothing } fn main() { let a = match Outer::Wrap(Inner::Value(1)) { Outer::Wrap(Inner::Value(v)) => v, Outer::Wrap(Inner::Empty) => 0, Outer::Nothing => -1 }; }",
        );
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected let");
        };
        let ExprKind::Match { arms, .. } = &init.kind else {
            panic!("expected match");
        };
        let Pattern::Enum { args, .. } = &arms[0].pattern else {
            panic!("expected enum pattern");
        };
        assert!(matches!(args[0], Pattern::Enum { .. }));

        parse("fn main() { let v = 3; let x = match v { value => value + 1 }; }");
    }

    #[test]
    fn parses_struct_patterns_with_shorthand_and_explicit_fields() {
        let program = parse(
            "struct Point { x: i64, y: i64 } fn main() { let p = Point { x: 1, y: 2 }; let v = match p { Point { x, y: other } => x + other, }; }",
        );
        let Stmt::Let { init, .. } = &program.functions[0].body.statements[1] else {
            panic!("expected let");
        };
        let ExprKind::Match { arms, .. } = &init.kind else {
            panic!("expected match");
        };
        let Pattern::Struct { fields, .. } = &arms[0].pattern else {
            panic!("expected struct pattern");
        };
        assert_eq!(fields.len(), 2);
        assert!(matches!(fields[0].pattern, Pattern::Binding { .. }));
    }

    #[test]
    fn parses_if_let_and_else_if_let() {
        let program = parse(
            "fn main() { if let Option::Some(v) = Option::Some(1) { print(\"a\"); } else if let Option::None = Option::None { print(\"b\"); } else { print(\"c\"); } }",
        );
        let Stmt::IfLet {
            pattern,
            else_block,
            ..
        } = &program.functions[0].body.statements[0]
        else {
            panic!("expected if let");
        };
        assert!(matches!(pattern, Pattern::Enum { .. }));
        let else_block = else_block.as_ref().expect("else block");
        assert!(matches!(else_block.statements[0], Stmt::IfLet { .. }));
    }

    #[test]
    fn match_arms_require_comma_or_brace() {
        let error = parse_source("fn main() { let x = match 1 { 1 => 2 3 => 4 }; }")
            .err()
            .expect("parse fails");
        assert!(error.message.contains("expected `,` or `}`"));
    }

    #[test]
    fn parses_while_let() {
        let program =
            parse("fn main() { while let Option::Some(value) = next() { print(\"x\"); } }");
        let Stmt::WhileLet { pattern, body, .. } = &program.functions[0].body.statements[0] else {
            panic!("expected while let");
        };
        assert!(matches!(pattern, Pattern::Enum { .. }));
        assert_eq!(body.statements.len(), 1);
    }

    #[test]
    fn parses_for_range_loops() {
        let program = parse(
            "fn main() { for i in 0..10 { } for j in 0..=3 { } for _ in start()..end() { } }",
        );
        let statements = &program.functions[0].body.statements;
        assert!(matches!(
            statements[0],
            Stmt::For {
                inclusive: false,
                ..
            }
        ));
        assert!(matches!(
            statements[1],
            Stmt::For {
                inclusive: true,
                ..
            }
        ));
        let Stmt::For {
            name, start, end, ..
        } = &statements[2]
        else {
            panic!("expected for");
        };
        assert_eq!(name, "_");
        assert!(matches!(start.kind, ExprKind::Call { .. }));
        assert!(matches!(end.kind, ExprKind::Call { .. }));
    }

    #[test]
    fn rejects_for_without_range() {
        let error = parse_source("fn main() { for i in 0 { } }")
            .err()
            .expect("parse fails");
        assert!(error.message.contains("expected `..` or `..=`"));
    }

    #[test]
    fn parses_generic_definitions_and_types() {
        let program = parse(
            "\
struct Pair<T, U> { first: T, second: U }
enum Maybe<T> { Nothing, Just(T) }
fn identity<T>(value: T) -> T { return value; }
fn nested(values: Pair<Maybe<i64>, [u8; 2]>, deep: Maybe<Maybe<i64>>) -> i64 { return 0; }",
        );
        assert_eq!(
            program.structs[0]
                .type_params
                .iter()
                .map(|p| p.name.as_str())
                .collect::<alloc::vec::Vec<_>>(),
            alloc::vec!["T", "U"]
        );
        assert_eq!(
            program.enums[0]
                .type_params
                .iter()
                .map(|p| p.name.as_str())
                .collect::<alloc::vec::Vec<_>>(),
            alloc::vec!["T"]
        );
        assert_eq!(
            program.functions[0]
                .type_params
                .iter()
                .map(|p| p.name.as_str())
                .collect::<alloc::vec::Vec<_>>(),
            alloc::vec!["T"]
        );
        let nested_param = &program.functions[1].params[0].ty;
        let TypeExprKind::Generic {
            path, arguments, ..
        } = &nested_param.kind
        else {
            panic!("expected generic type");
        };
        assert_eq!(path, "Pair");
        assert_eq!(arguments.len(), 2);
        assert!(matches!(
            arguments[1].kind,
            TypeExprKind::Array { length: 2, .. }
        ));
        let deep_param = &program.functions[1].params[1].ty;
        let TypeExprKind::Generic { arguments, .. } = &deep_param.kind else {
            panic!("expected generic type");
        };
        assert!(matches!(arguments[0].kind, TypeExprKind::Generic { .. }));
    }

    #[test]
    fn rejects_invalid_type_parameter_lists() {
        assert!(parse_source("fn f<T, T>() {}")
            .err()
            .expect("parse fails")
            .message
            .contains("declared more than once"));
        assert!(parse_source("fn f<i64>() {}")
            .err()
            .expect("parse fails")
            .message
            .contains("conflicts with a built-in type"));
        assert!(parse_source("fn f<>() {}")
            .err()
            .expect("parse fails")
            .message
            .contains("cannot be empty"));
        assert!(parse_source("const X<T>: i64 = 1;")
            .err()
            .expect("parse fails")
            .message
            .contains("cannot be generic"));
    }
}
