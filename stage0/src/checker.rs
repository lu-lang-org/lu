//! Type checker for Lu0. Collects every error it can find, then reports
//! them all, and produces the type information the code generator needs.

use std::collections::{HashMap, HashSet};
use std::fmt;

use crate::ast::*;
use crate::diag::{Diag, Span};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ty {
    Int,
    Bool,
    Str,
    Unit,
    Struct(String),
    Enum(String),
    /// The type of expressions that never produce a value (`return`, `panic`).
    Never,
    /// Placeholder after an error, compatible with everything to avoid cascades.
    Error,
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Ty::Int => write!(f, "int"),
            Ty::Bool => write!(f, "bool"),
            Ty::Str => write!(f, "str"),
            Ty::Unit => write!(f, "no value"),
            Ty::Struct(name) | Ty::Enum(name) => write!(f, "{name}"),
            Ty::Never => write!(f, "never"),
            Ty::Error => write!(f, "<error>"),
        }
    }
}

impl Ty {
    fn is_error(&self) -> bool {
        matches!(self, Ty::Error)
    }

    /// Whether a value of type `self` can be used where `expected` is required.
    /// `Never` does not fit: an expression that never produces a value cannot
    /// be used as one (only `if`/`match` branches may diverge).
    fn fits(&self, expected: &Ty) -> bool {
        self == expected || self.is_error() || expected.is_error()
    }

    /// The name of a user-defined type, if this is one.
    pub fn type_name(&self) -> Option<&str> {
        match self {
            Ty::Struct(name) | Ty::Enum(name) => Some(name),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FnSig {
    pub params: Vec<(String, Mode, Ty)>,
    pub ret: Ty,
}

#[derive(Debug, Clone)]
pub struct MethodSig {
    pub recv_mode: Mode,
    pub sig: FnSig,
}

#[derive(Debug, Clone)]
pub struct StructInfo {
    pub fields: Vec<(String, Ty)>,
    pub is_copy: bool,
}

impl StructInfo {
    pub fn field(&self, name: &str) -> Option<&Ty> {
        self.fields.iter().find(|(n, _)| n == name).map(|(_, t)| t)
    }
}

#[derive(Debug, Clone)]
pub struct VariantInfo {
    pub name: String,
    pub fields: Vec<(String, Ty)>,
    /// Fields stored behind a pointer because their type contains this enum.
    pub boxed: Vec<bool>,
}

#[derive(Debug, Clone)]
pub struct EnumInfo {
    pub variants: Vec<VariantInfo>,
}

impl EnumInfo {
    pub fn variant(&self, name: &str) -> Option<(usize, &VariantInfo)> {
        self.variants.iter().enumerate().find(|(_, v)| v.name == name)
    }

    /// An enum without payloads, comparable with `==`.
    pub fn is_plain(&self) -> bool {
        self.variants.iter().all(|v| v.fields.is_empty())
    }
}

/// Everything later phases need to know about a checked program.
#[derive(Debug, Default)]
pub struct Info {
    pub expr_types: HashMap<NodeId, Ty>,
    pub structs: HashMap<String, StructInfo>,
    pub enums: HashMap<String, EnumInfo>,
    /// Structs and enums, ordered so every type comes after the types it
    /// contains by value.
    pub type_order: Vec<String>,
    pub fns: HashMap<String, FnSig>,
    /// Keyed by (type name, method name).
    pub methods: HashMap<(String, String), MethodSig>,
    pub consts: HashMap<String, Ty>,
    /// `Enum.Variant` and `Enum.Variant(...)` expressions: (enum, variant index).
    pub variant_refs: HashMap<NodeId, (String, usize)>,
}

impl Info {
    pub fn ty(&self, expr: &Expr) -> &Ty {
        self.expr_types.get(&expr.id).unwrap_or(&Ty::Error)
    }

    pub fn is_enum(&self, name: &str) -> bool {
        self.enums.contains_key(name)
    }
}

const BUILTINS: [&str; 2] = ["print", "panic"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalKind {
    Let,
    Var,
    Param(Mode),
    LoopVar,
    MatchBinding,
}

#[derive(Debug, Clone)]
struct Local {
    ty: Ty,
    kind: LocalKind,
}

impl Local {
    fn mutable(&self) -> bool {
        matches!(self.kind, LocalKind::Var | LocalKind::Param(Mode::Mut))
    }
}

struct Checker {
    info: Info,
    diags: Vec<Diag>,
    scopes: Vec<HashMap<String, Local>>,
    ret: Ty,
    loop_depth: usize,
    in_loop_header: bool,
}

pub fn check(program: &Program) -> Result<Info, Vec<Diag>> {
    let mut checker = Checker {
        info: Info::default(),
        diags: Vec::new(),
        scopes: Vec::new(),
        ret: Ty::Unit,
        loop_depth: 0,
        in_loop_header: false,
    };
    checker.collect(program);
    // Constants first, so functions can use constants declared after them.
    for item in &program.items {
        if let Item::Const(c) = item {
            checker.check_const(c);
        }
    }
    for item in &program.items {
        if let Item::Fn(f) = item {
            checker.check_fn(f);
        }
    }
    if checker.diags.is_empty() {
        Ok(checker.info)
    } else {
        checker.diags.sort_by_key(|d| d.span.start);
        Err(checker.diags)
    }
}

/// Unifies the types of `if`/`match` branches; `None` on a mismatch.
fn unify(a: &Ty, b: &Ty) -> Option<Ty> {
    match (a, b) {
        (Ty::Never, other) | (other, Ty::Never) => Some(other.clone()),
        (Ty::Error, _) | (_, Ty::Error) => Some(Ty::Error),
        (a, b) if a == b => Some(a.clone()),
        _ => None,
    }
}

impl Checker {
    fn error(&mut self, diag: Diag) {
        self.diags.push(diag);
    }

    // -------------------------------------------------------- declarations

    fn collect(&mut self, program: &Program) {
        let mut names: HashMap<String, Span> = HashMap::new();
        let mut declare = |checker: &mut Checker, name: &str, span: Span| {
            if BUILTINS.contains(&name) {
                checker.error(Diag::new(format!("`{name}` is a built-in function and cannot be redefined"), span));
            } else if names.contains_key(name) {
                checker.error(Diag::new(format!("`{name}` is declared more than once"), span));
            } else {
                names.insert(name.to_string(), span);
            }
        };

        // Type names first, so any field or parameter can refer to any type.
        for item in &program.items {
            match item {
                Item::Struct(s) => {
                    declare(self, &s.name, s.name_span);
                    self.info.structs.insert(s.name.clone(), StructInfo { fields: Vec::new(), is_copy: s.is_copy });
                }
                Item::Enum(e) => {
                    declare(self, &e.name, e.name_span);
                    self.info.enums.insert(e.name.clone(), EnumInfo { variants: Vec::new() });
                }
                _ => {}
            }
        }
        for item in &program.items {
            match item {
                Item::Struct(s) => self.collect_struct(s),
                Item::Enum(e) => self.collect_enum(e),
                Item::Fn(f) if f.receiver.is_some() => self.collect_method(f),
                Item::Fn(f) => {
                    declare(self, &f.name, f.name_span);
                    let sig = self.fn_sig(f);
                    self.info.fns.insert(f.name.clone(), sig);
                }
                Item::Const(c) => declare(self, &c.name, c.name_span),
            }
        }
        self.order_types(program);

        match program.items.iter().find_map(|i| match i {
            Item::Fn(f) if f.name == "main" && f.receiver.is_none() => Some(f),
            _ => None,
        }) {
            None => self.error(Diag::new("the program has no `main` function", Span::new(0, 0))
                .with_help("add `fn main() { }`")),
            Some(main) => {
                if !main.params.is_empty() || main.ret.is_some() {
                    self.error(Diag::new("`main` must take no parameters and return nothing", main.name_span));
                }
            }
        }
    }

    fn resolve_type(&mut self, ty: &TypeExpr) -> Ty {
        match ty.name.as_str() {
            "int" => Ty::Int,
            "bool" => Ty::Bool,
            "str" => Ty::Str,
            "uint" | "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "byte" | "f32" | "f64"
            | "rune" | "Duration" => {
                self.error(
                    Diag::new(format!("type `{}` is not supported in Lu0 yet", ty.name), ty.span)
                        .with_help("Lu0 supports `int`, `bool`, `str`, structs and enums"),
                );
                Ty::Error
            }
            name if self.info.structs.contains_key(name) => Ty::Struct(name.to_string()),
            name if self.info.enums.contains_key(name) => Ty::Enum(name.to_string()),
            name => {
                self.error(Diag::new(format!("unknown type `{name}`"), ty.span));
                Ty::Error
            }
        }
    }

    fn resolve_fields(&mut self, decls: &[FieldDecl], what: &str) -> Vec<(String, Ty)> {
        let mut fields: Vec<(String, Ty)> = Vec::new();
        for field in decls {
            let ty = self.resolve_type(&field.ty);
            if fields.iter().any(|(n, _)| n == &field.name) {
                self.error(Diag::new(format!("{what} `{}` is declared more than once", field.name), field.span));
                continue;
            }
            fields.push((field.name.clone(), ty));
        }
        fields
    }

    fn collect_struct(&mut self, s: &StructDecl) {
        let fields = self.resolve_fields(&s.fields, "field");
        if s.is_copy {
            for (field, decl) in fields.iter().zip(&s.fields) {
                let is_copy = match &field.1 {
                    Ty::Int | Ty::Bool | Ty::Error => true,
                    Ty::Struct(name) => self.info.structs.get(name).is_some_and(|s| s.is_copy),
                    _ => false,
                };
                if !is_copy {
                    self.error(
                        Diag::new(format!("`copy struct {}` has a field of non-copy type `{}`", s.name, field.1), decl.span)
                            .with_help("copy structs can only contain `int`, `bool` and other copy structs"),
                    );
                }
            }
        }
        self.info.structs.get_mut(&s.name).unwrap().fields = fields;
    }

    fn collect_enum(&mut self, e: &EnumDecl) {
        let mut variants: Vec<VariantInfo> = Vec::new();
        for v in &e.variants {
            if variants.iter().any(|existing| existing.name == v.name) {
                self.error(Diag::new(format!("variant `{}` is declared more than once", v.name), v.span));
                continue;
            }
            let fields = self.resolve_fields(&v.fields, "variant field");
            let boxed = vec![false; fields.len()];
            variants.push(VariantInfo { name: v.name.clone(), fields, boxed });
        }
        if variants.is_empty() {
            self.error(Diag::new(format!("enum `{}` has no variants", e.name), e.name_span));
        }
        self.info.enums.get_mut(&e.name).unwrap().variants = variants;
    }

    fn collect_method(&mut self, f: &FnDecl) {
        let receiver = f.receiver.as_ref().unwrap();
        let recv_ty = self.resolve_type(&receiver.ty);
        let Some(type_name) = recv_ty.type_name().map(str::to_string) else {
            if !recv_ty.is_error() {
                self.error(Diag::new("methods can only be declared on structs and enums", receiver.ty.span));
            }
            return;
        };
        let sig = self.fn_sig(f);
        if sig.params.iter().any(|(n, ..)| n == &receiver.name) {
            self.error(Diag::new(format!("parameter `{}` has the same name as the receiver", receiver.name), receiver.span));
        }
        let key = (type_name.clone(), f.name.clone());
        if self.info.methods.contains_key(&key) {
            self.error(Diag::new(format!("method `{}` is declared more than once for `{type_name}`", f.name), f.name_span));
            return;
        }
        self.info.methods.insert(key, MethodSig { recv_mode: receiver.mode, sig });
    }

    /// Orders types by containment, boxes recursive enum fields, and rejects
    /// structs that contain themselves.
    fn order_types(&mut self, program: &Program) {
        let names: Vec<(String, Span)> = program
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Struct(s) => Some((s.name.clone(), s.name_span)),
                Item::Enum(e) => Some((e.name.clone(), e.name_span)),
                _ => None,
            })
            .collect();

        // Box every enum field whose type can reach the enum again by value.
        let enum_names: Vec<String> = self.info.enums.keys().cloned().collect();
        for enum_name in &enum_names {
            let mut variants = self.info.enums[enum_name].variants.clone();
            for v in &mut variants {
                for (i, (_, ty)) in v.fields.iter().enumerate() {
                    if let Some(target) = ty.type_name() {
                        v.boxed[i] = target == enum_name || self.reaches(target, enum_name);
                    }
                }
            }
            self.info.enums.get_mut(enum_name).unwrap().variants = variants;
        }

        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            Visiting,
            Done,
        }
        fn visit(
            name: &str,
            checker: &Checker,
            marks: &mut HashMap<String, Mark>,
            order: &mut Vec<String>,
            cycle: &mut Option<String>,
        ) {
            match marks.get(name) {
                Some(Mark::Done) => return,
                Some(Mark::Visiting) => {
                    cycle.get_or_insert_with(|| name.to_string());
                    return;
                }
                None => {}
            }
            marks.insert(name.to_string(), Mark::Visiting);
            for target in checker.unboxed_edges(name) {
                visit(&target, checker, marks, order, cycle);
            }
            marks.insert(name.to_string(), Mark::Done);
            order.push(name.to_string());
        }

        let mut marks = HashMap::new();
        let mut order = Vec::new();
        for (name, _) in &names {
            let mut cycle = None;
            visit(name, self, &mut marks, &mut order, &mut cycle);
            if let Some(cyclic) = cycle {
                let span = names.iter().find(|(n, _)| *n == cyclic).map(|(_, s)| *s).unwrap_or_default();
                self.error(
                    Diag::new(format!("struct `{cyclic}` contains itself"), span)
                        .with_help("a struct cannot contain itself; use an enum, whose recursive fields are boxed"),
                );
            }
        }
        self.info.type_order = order;
    }

    /// Types contained by value in `name`, ignoring boxed enum fields.
    fn unboxed_edges(&self, name: &str) -> Vec<String> {
        if let Some(s) = self.info.structs.get(name) {
            return s.fields.iter().filter_map(|(_, t)| t.type_name().map(str::to_string)).collect();
        }
        let mut out = Vec::new();
        if let Some(e) = self.info.enums.get(name) {
            for v in &e.variants {
                for ((_, ty), boxed) in v.fields.iter().zip(&v.boxed) {
                    if let (Some(target), false) = (ty.type_name(), *boxed) {
                        out.push(target.to_string());
                    }
                }
            }
        }
        out
    }

    /// Whether type `from` contains type `to` by value, directly or not.
    fn reaches(&self, from: &str, to: &str) -> bool {
        let mut stack = vec![from.to_string()];
        let mut seen = HashSet::new();
        while let Some(name) = stack.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            let mut targets: Vec<String> = Vec::new();
            if let Some(s) = self.info.structs.get(&name) {
                targets.extend(s.fields.iter().filter_map(|(_, t)| t.type_name().map(str::to_string)));
            }
            if let Some(e) = self.info.enums.get(&name) {
                for v in &e.variants {
                    targets.extend(v.fields.iter().filter_map(|(_, t)| t.type_name().map(str::to_string)));
                }
            }
            for t in targets {
                if t == to {
                    return true;
                }
                stack.push(t);
            }
        }
        false
    }

    /// Whether a value of this type can be left out of a struct literal.
    fn has_zero(&self, ty: &Ty) -> bool {
        self.has_zero_inner(ty, &mut HashSet::new())
    }

    /// `visiting` guards against structs that contain themselves (reported elsewhere).
    fn has_zero_inner(&self, ty: &Ty, visiting: &mut HashSet<String>) -> bool {
        match ty {
            Ty::Int | Ty::Bool | Ty::Str | Ty::Error => true,
            Ty::Struct(name) => {
                if !visiting.insert(name.clone()) {
                    return true;
                }
                let fields = &self.info.structs[name].fields;
                let result = fields.iter().all(|(_, t)| self.has_zero_inner(t, visiting));
                visiting.remove(name);
                result
            }
            Ty::Enum(_) | Ty::Unit | Ty::Never => false,
        }
    }

    fn fn_sig(&mut self, f: &FnDecl) -> FnSig {
        let mut params = Vec::new();
        let mut seen = HashSet::new();
        for p in &f.params {
            if !seen.insert(p.name.clone()) {
                self.error(Diag::new(format!("parameter `{}` is declared more than once", p.name), p.span));
            }
            let ty = self.resolve_type(&p.ty);
            params.push((p.name.clone(), p.mode, ty));
        }
        let ret = match &f.ret {
            Some(t) => self.resolve_type(t),
            None => Ty::Unit,
        };
        FnSig { params, ret }
    }

    fn check_const(&mut self, c: &ConstDecl) {
        let is_literal = match &c.value.kind {
            ExprKind::Int(_) | ExprKind::Bool(_) => true,
            ExprKind::Str(segments) => segments.iter().all(|s| matches!(s, StrSegment::Text(_))),
            _ => false,
        };
        let ty = self.check_expr(&c.value);
        if !is_literal {
            self.error(
                Diag::new("a constant must be a literal in Lu0", c.value.span)
                    .with_help("use an integer, `true`/`false`, or a string without interpolation"),
            );
        }
        let ty = match &c.ty {
            Some(declared) => {
                let declared = self.resolve_type(declared);
                self.expect_type(&ty, &declared, c.value.span);
                declared
            }
            None => ty,
        };
        self.info.consts.insert(c.name.clone(), ty);
    }

    // ----------------------------------------------------------- functions

    fn check_fn(&mut self, f: &FnDecl) {
        let (sig, receiver) = match &f.receiver {
            None => (self.info.fns[&f.name].clone(), None),
            Some(receiver) => {
                let recv_ty = self.peek_type(&receiver.ty);
                let key = (recv_ty.type_name().unwrap_or("").to_string(), f.name.clone());
                match self.info.methods.get(&key) {
                    Some(m) => (m.sig.clone(), Some((receiver, recv_ty))),
                    None => return, // invalid receiver, already reported
                }
            }
        };
        self.ret = sig.ret.clone();
        self.scopes.push(HashMap::new());
        if let Some((receiver, recv_ty)) = receiver {
            self.scopes
                .last_mut()
                .unwrap()
                .insert(receiver.name.clone(), Local { ty: recv_ty, kind: LocalKind::Param(receiver.mode) });
        }
        for (name, mode, ty) in &sig.params {
            self.scopes
                .last_mut()
                .unwrap()
                .insert(name.clone(), Local { ty: ty.clone(), kind: LocalKind::Param(*mode) });
        }
        self.check_block(&f.body);
        self.scopes.pop();

        if sig.ret != Ty::Unit && !sig.ret.is_error() && !block_diverges(&f.body) {
            let what = if f.receiver.is_some() { "method" } else { "function" };
            self.error(
                Diag::new(format!("{what} `{}` may finish without returning a `{}`", f.name, sig.ret), f.name_span)
                    .with_help("add a `return` at the end"),
            );
        }
    }

    /// Resolves a type that was already validated during collection.
    fn peek_type(&self, ty: &TypeExpr) -> Ty {
        match ty.name.as_str() {
            "int" => Ty::Int,
            "bool" => Ty::Bool,
            "str" => Ty::Str,
            name if self.info.structs.contains_key(name) => Ty::Struct(name.to_string()),
            name if self.info.enums.contains_key(name) => Ty::Enum(name.to_string()),
            _ => Ty::Error,
        }
    }

    fn lookup(&self, name: &str) -> Option<&Local> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }

    fn declare_local(&mut self, name: &str, span: Span, local: Local) {
        let scope = self.scopes.last_mut().unwrap();
        if scope.contains_key(name) {
            self.diags.push(
                Diag::new(format!("`{name}` is already declared in this scope"), span)
                    .with_help("use a different name, or assign with `=` if it is a `var`"),
            );
            return;
        }
        scope.insert(name.to_string(), local);
    }

    fn check_block(&mut self, block: &Block) {
        self.scopes.push(HashMap::new());
        for stmt in &block.stmts {
            self.check_stmt(stmt);
        }
        self.scopes.pop();
    }

    /// Checks a block whose last statement is its value.
    fn check_value_block(&mut self, block: &Block) -> Ty {
        self.scopes.push(HashMap::new());
        let Some((last, rest)) = block.stmts.split_last() else {
            self.scopes.pop();
            self.error(Diag::new("this block must end with a value", block.span));
            return Ty::Error;
        };
        for stmt in rest {
            self.check_stmt(stmt);
        }
        let ty = match last {
            Stmt::Expr(e) => self.check_value_expr(e),
            Stmt::Return(..) | Stmt::Break(_) | Stmt::Continue(_) => {
                self.check_stmt(last);
                Ty::Never
            }
            _ => {
                self.check_stmt(last);
                self.error(Diag::new("this block must end with a value", block.span));
                Ty::Error
            }
        };
        self.scopes.pop();
        ty
    }

    fn check_stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Let { name, name_span, mutable, ty, value } => {
                let value_ty = self.check_value_expr(value);
                let value_ty = match value_ty {
                    Ty::Unit | Ty::Never => {
                        self.error(Diag::new("this expression has no value", value.span));
                        Ty::Error
                    }
                    other => other,
                };
                let ty = match ty {
                    Some(declared) => {
                        let declared = self.resolve_type(declared);
                        self.expect_type(&value_ty, &declared, value.span);
                        declared
                    }
                    None => value_ty,
                };
                let kind = if *mutable { LocalKind::Var } else { LocalKind::Let };
                if name != "_" {
                    self.declare_local(name, *name_span, Local { ty, kind });
                }
            }
            Stmt::Assign { target, op, value } => self.check_assign(target, *op, value),
            Stmt::Expr(e) => self.check_stmt_expr(e, true),
            Stmt::Return(value, span) => {
                let expected = self.ret.clone();
                match value {
                    Some(v) => {
                        let ty = self.check_value_expr(v);
                        if expected == Ty::Unit {
                            self.error(Diag::new("this function does not return a value", v.span));
                        } else {
                            self.expect_type(&ty, &expected, v.span);
                        }
                    }
                    None if expected != Ty::Unit && !expected.is_error() => {
                        self.error(Diag::new(format!("this function must return a `{expected}`"), *span));
                    }
                    None => {}
                }
            }
            Stmt::Break(span) | Stmt::Continue(span) => {
                let word = if matches!(stmt, Stmt::Break(_)) { "break" } else { "continue" };
                if self.in_loop_header {
                    self.error(Diag::new(format!("`{word}` cannot be used in a loop header"), *span));
                } else if self.loop_depth == 0 {
                    self.error(Diag::new(format!("`{word}` outside of a loop"), *span));
                }
            }
            Stmt::For(f) => self.check_for(f),
        }
    }

    /// An expression whose value is discarded. With `strict`, values other
    /// than calls, `if` and `match` are reported as unused.
    fn check_stmt_expr(&mut self, e: &Expr, strict: bool) {
        match &e.kind {
            ExprKind::If { .. } => {
                self.check_if(e, false);
            }
            ExprKind::Match { .. } => {
                self.check_match(e, false);
            }
            ExprKind::Call { .. } | ExprKind::MethodCall { .. } => {
                self.check_expr(e);
                // `Enum.Variant(...)` builds a value; it is not a call with effects.
                if strict && self.info.variant_refs.contains_key(&e.id) {
                    self.error(
                        Diag::new("the result of this expression is unused", e.span)
                            .with_help("assign it with `let`, or remove it"),
                    );
                }
            }
            _ => {
                self.check_expr(e);
                if strict {
                    self.error(
                        Diag::new("the result of this expression is unused", e.span)
                            .with_help("assign it with `let`, or remove it"),
                    );
                }
            }
        }
    }

    fn check_for(&mut self, f: &ForStmt) {
        self.scopes.push(HashMap::new());
        // A `break` in the header would be ambiguous: is it for this loop or
        // the enclosing one? Lu0 rejects it.
        let saved_header = std::mem::replace(&mut self.in_loop_header, true);
        match &f.kind {
            ForKind::Infinite => {}
            ForKind::Cond(cond) => {
                let ty = self.check_value_expr(cond);
                self.expect_type(&ty, &Ty::Bool, cond.span);
            }
            ForKind::Range { var, var_span, start, end } => {
                let start_ty = self.check_value_expr(start);
                self.expect_type(&start_ty, &Ty::Int, start.span);
                let end_ty = self.check_value_expr(end);
                self.expect_type(&end_ty, &Ty::Int, end.span);
                if var != "_" {
                    self.declare_local(var, *var_span, Local { ty: Ty::Int, kind: LocalKind::LoopVar });
                }
            }
        }
        self.in_loop_header = false;
        self.loop_depth += 1;
        self.check_block(&f.body);
        self.loop_depth -= 1;
        self.in_loop_header = saved_header;
        self.scopes.pop();
    }

    fn check_assign(&mut self, target: &Expr, op: AssignOp, value: &Expr) {
        let target_ty = self.check_expr(target);
        let value_ty = self.check_value_expr(value);
        if let Err(diag) = self.check_place(target) {
            self.error(diag);
        }
        match op {
            AssignOp::Set => self.expect_type(&value_ty, &target_ty, value.span),
            AssignOp::Add if target_ty == Ty::Str => self.expect_type(&value_ty, &Ty::Str, value.span),
            _ => {
                self.expect_type(&target_ty, &Ty::Int, target.span);
                self.expect_type(&value_ty, &Ty::Int, value.span);
            }
        }
    }

    /// Checks that `expr` is a place rooted in a mutable binding.
    fn check_place(&self, expr: &Expr) -> Result<(), Diag> {
        match &expr.kind {
            ExprKind::Ident(name) => match self.lookup(name) {
                Some(local) if local.mutable() => Ok(()),
                Some(local) => {
                    let help = match local.kind {
                        LocalKind::Param(Mode::Read) => {
                            format!("parameters are read-only; declare it as `{name}: mut T` to modify it")
                        }
                        LocalKind::Param(_) => format!("copy it into a `var` first: `var {name}2 = {name}`"),
                        LocalKind::LoopVar => "loop variables cannot be modified".to_string(),
                        LocalKind::MatchBinding => "match bindings are read-only".to_string(),
                        _ => format!("declare it with `var {name}` instead of `let {name}`"),
                    };
                    Err(Diag::new(format!("cannot modify `{name}`"), expr.span).with_help(help))
                }
                None if self.info.consts.contains_key(name) => {
                    Err(Diag::new(format!("cannot modify the constant `{name}`"), expr.span))
                }
                None if self.is_global_name(name) => Err(Diag::new("this expression cannot be modified", expr.span)),
                None => Ok(()), // already reported as undeclared
            },
            ExprKind::Field(base, ..) if !self.is_variant_ref(base) => self.check_place(base),
            _ => Err(Diag::new("this expression cannot be modified", expr.span)),
        }
    }

    fn is_global_name(&self, name: &str) -> bool {
        self.info.fns.contains_key(name)
            || self.info.structs.contains_key(name)
            || self.info.enums.contains_key(name)
            || BUILTINS.contains(&name)
    }

    /// Whether `base` (of `base.Variant`) names an enum type rather than a value.
    fn is_variant_ref(&self, base: &Expr) -> bool {
        match &base.kind {
            ExprKind::Ident(name) => self.lookup(name).is_none() && self.info.enums.contains_key(name),
            _ => false,
        }
    }

    // --------------------------------------------------------- expressions

    fn expect_type(&mut self, actual: &Ty, expected: &Ty, span: Span) {
        if !actual.fits(expected) {
            self.error(Diag::new(format!("expected `{expected}`, found `{actual}`"), span));
        }
    }

    fn record(&mut self, expr: &Expr, ty: Ty) -> Ty {
        self.info.expr_types.insert(expr.id, ty.clone());
        ty
    }

    /// Checks an expression used as a value (an `if` must then have `else`).
    fn check_value_expr(&mut self, expr: &Expr) -> Ty {
        match expr.kind {
            ExprKind::If { .. } => self.check_if(expr, true),
            ExprKind::Match { .. } => self.check_match(expr, true),
            _ => self.check_expr(expr),
        }
    }

    fn check_expr(&mut self, expr: &Expr) -> Ty {
        let ty = match &expr.kind {
            ExprKind::Int(_) => Ty::Int,
            ExprKind::Bool(_) => Ty::Bool,
            ExprKind::Str(segments) => {
                for segment in segments {
                    if let StrSegment::Expr(e) = segment {
                        let ty = self.check_value_expr(e);
                        if !matches!(ty, Ty::Int | Ty::Bool | Ty::Str | Ty::Error) {
                            self.error(Diag::new(format!("cannot interpolate a value of type `{ty}`"), e.span));
                        }
                    }
                }
                Ty::Str
            }
            ExprKind::Ident(name) => self.check_ident(name, expr.span),
            ExprKind::Unary(op, operand) => {
                let ty = self.check_value_expr(operand);
                let expected = if *op == UnOp::Neg { Ty::Int } else { Ty::Bool };
                self.expect_type(&ty, &expected, operand.span);
                expected
            }
            ExprKind::Binary(op, left, right) => self.check_binary(*op, left, right),
            ExprKind::Call { callee, callee_span, args } => self.check_call(callee, *callee_span, args),
            ExprKind::Field(base, field, field_span) => {
                if self.is_variant_ref(base) {
                    self.check_variant(expr, base, field, *field_span, None)
                } else {
                    self.check_field(base, field, *field_span)
                }
            }
            ExprKind::MethodCall { receiver, method, method_span, args } => {
                if self.is_variant_ref(receiver) {
                    self.check_variant(expr, receiver, method, *method_span, Some(args))
                } else {
                    self.check_method_call(receiver, method, *method_span, args)
                }
            }
            ExprKind::StructLit { name, fields } => self.check_struct_lit(name, fields, expr.span),
            ExprKind::If { .. } => self.check_if(expr, true),
            ExprKind::Match { .. } => self.check_match(expr, true),
        };
        self.record(expr, ty)
    }

    fn check_ident(&mut self, name: &str, span: Span) -> Ty {
        if let Some(local) = self.lookup(name) {
            return local.ty.clone();
        }
        if let Some(ty) = self.info.consts.get(name) {
            return ty.clone();
        }
        let diag = if self.info.fns.contains_key(name) || BUILTINS.contains(&name) {
            Diag::new(format!("`{name}` is a function; call it with `{name}(...)`"), span)
        } else if self.info.structs.contains_key(name) {
            Diag::new(format!("`{name}` is a type, not a value"), span)
                .with_help(format!("create a value with `{name}{{ ... }}`"))
        } else if self.info.enums.contains_key(name) {
            Diag::new(format!("`{name}` is a type, not a value"), span)
                .with_help(format!("create a value with `{name}.Variant`"))
        } else {
            Diag::new(format!("`{name}` is not declared"), span)
        };
        self.error(diag);
        Ty::Error
    }

    fn check_field(&mut self, base: &Expr, field: &str, field_span: Span) -> Ty {
        let base_ty = self.check_value_expr(base);
        match &base_ty {
            Ty::Struct(name) => match self.info.structs[name].field(field) {
                Some(ty) => ty.clone(),
                None => {
                    let mut diag = Diag::new(format!("struct `{name}` has no field `{field}`"), field_span);
                    if self.info.methods.contains_key(&(name.clone(), field.to_string())) {
                        diag = diag.with_help(format!("`{field}` is a method; call it with `.{field}()`"));
                    }
                    self.error(diag);
                    Ty::Error
                }
            },
            Ty::Error => Ty::Error,
            Ty::Enum(name) => {
                self.error(
                    Diag::new(format!("enum `{name}` has no fields"), field_span)
                        .with_help("use `match` to read the fields of a variant"),
                );
                Ty::Error
            }
            other => {
                self.error(Diag::new(format!("type `{other}` has no fields"), field_span));
                Ty::Error
            }
        }
    }

    /// `Enum.Variant` (`args` is `None`) or `Enum.Variant(args)`.
    fn check_variant(&mut self, expr: &Expr, base: &Expr, variant: &str, span: Span, args: Option<&Vec<Arg>>) -> Ty {
        let ExprKind::Ident(enum_name) = &base.kind else { unreachable!() };
        let info = self.info.enums[enum_name].clone();
        let Some((index, v)) = info.variant(variant) else {
            if let Some(args) = args {
                for arg in args {
                    self.check_value_expr(&arg.expr);
                }
            }
            self.error(Diag::new(format!("enum `{enum_name}` has no variant `{variant}`"), span));
            return Ty::Error;
        };
        match args {
            None if !v.fields.is_empty() => {
                let names: Vec<&str> = v.fields.iter().map(|(n, _)| n.as_str()).collect();
                self.error(
                    Diag::new(format!("variant `{variant}` has fields"), span)
                        .with_help(format!("build it with `{enum_name}.{variant}({})`", names.join(", "))),
                );
            }
            None => {}
            Some(args) => {
                if v.fields.is_empty() {
                    self.error(
                        Diag::new(format!("variant `{variant}` has no fields"), span)
                            .with_help(format!("write `{enum_name}.{variant}` without parentheses")),
                    );
                }
                let params: Vec<(String, Mode, Ty)> =
                    v.fields.iter().map(|(n, t)| (n.clone(), Mode::Own, t.clone())).collect();
                if !v.fields.is_empty() {
                    self.check_args(&format!("{enum_name}.{variant}"), span, &params, args);
                } else {
                    for arg in args {
                        self.check_value_expr(&arg.expr);
                    }
                }
            }
        }
        self.info.variant_refs.insert(expr.id, (enum_name.clone(), index));
        Ty::Enum(enum_name.clone())
    }

    fn check_binary(&mut self, op: BinOp, left: &Expr, right: &Expr) -> Ty {
        let l = self.check_value_expr(left);
        let r = self.check_value_expr(right);
        if l.is_error() || r.is_error() {
            return match op {
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
                    if l == Ty::Str || r == Ty::Str { Ty::Str } else { Ty::Error }
                }
                _ => Ty::Bool,
            };
        }
        let mismatch = |checker: &mut Checker| {
            checker.error(Diag::new(
                format!("cannot apply `{}` to `{l}` and `{r}`", op.symbol()),
                left.span.to(right.span),
            ));
        };
        match op {
            BinOp::Add => match (&l, &r) {
                (Ty::Int, Ty::Int) => Ty::Int,
                (Ty::Str, Ty::Str) => Ty::Str,
                _ => {
                    mismatch(self);
                    Ty::Error
                }
            },
            BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
                if l != Ty::Int || r != Ty::Int {
                    mismatch(self);
                }
                Ty::Int
            }
            BinOp::Eq | BinOp::Ne => {
                match &l {
                    _ if l != r => mismatch(self),
                    Ty::Int | Ty::Bool | Ty::Str => {}
                    Ty::Enum(name) if self.info.enums[name].is_plain() => {}
                    Ty::Enum(name) => self.error(
                        Diag::new(format!("values of enum `{name}` cannot be compared with `{}`", op.symbol()), left.span.to(right.span))
                            .with_help("only enums without fields support `==`; use `match` instead"),
                    ),
                    _ => mismatch(self),
                }
                Ty::Bool
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                if l != Ty::Int || r != Ty::Int {
                    mismatch(self);
                }
                Ty::Bool
            }
            BinOp::And | BinOp::Or => {
                if l != Ty::Bool || r != Ty::Bool {
                    mismatch(self);
                }
                Ty::Bool
            }
        }
    }

    fn check_call(&mut self, callee: &str, callee_span: Span, args: &[Arg]) -> Ty {
        if BUILTINS.contains(&callee) {
            return self.check_builtin(callee, callee_span, args);
        }
        let Some(sig) = self.info.fns.get(callee).cloned() else {
            for arg in args {
                self.check_value_expr(&arg.expr);
            }
            let diag = if self.lookup(callee).is_some() || self.info.consts.contains_key(callee) {
                Diag::new(format!("`{callee}` is not a function"), callee_span)
            } else if self.info.structs.contains_key(callee) {
                Diag::new(format!("`{callee}` is a type, not a function"), callee_span)
                    .with_help(format!("create a value with `{callee}{{ ... }}`"))
            } else if self.info.enums.contains_key(callee) {
                Diag::new(format!("`{callee}` is a type, not a function"), callee_span)
                    .with_help(format!("create a value with `{callee}.Variant(...)`"))
            } else {
                Diag::new(format!("function `{callee}` is not declared"), callee_span)
            };
            self.error(diag);
            return Ty::Error;
        };
        self.check_args(&format!("`{callee}`"), callee_span, &sig.params, args);
        let operands: Vec<(bool, &Expr)> = args.iter().map(|a| (a.mut_mark, &a.expr)).collect();
        self.check_exclusivity(&operands);
        sig.ret
    }

    fn check_method_call(&mut self, receiver: &Expr, method: &str, span: Span, args: &[Arg]) -> Ty {
        let recv_ty = self.check_value_expr(receiver);
        let Some(type_name) = recv_ty.type_name().map(str::to_string) else {
            for arg in args {
                self.check_value_expr(&arg.expr);
            }
            if !recv_ty.is_error() {
                self.error(Diag::new(format!("type `{recv_ty}` has no methods"), span));
            }
            return Ty::Error;
        };
        let Some(m) = self.info.methods.get(&(type_name.clone(), method.to_string())).cloned() else {
            for arg in args {
                self.check_value_expr(&arg.expr);
            }
            let is_field = self.info.structs.get(&type_name).is_some_and(|s| s.field(method).is_some());
            let mut diag = Diag::new(format!("type `{type_name}` has no method `{method}`"), span);
            if is_field {
                diag = diag.with_help(format!("`{method}` is a field; read it with `.{method}` without parentheses"));
            }
            self.error(diag);
            return Ty::Error;
        };
        if m.recv_mode == Mode::Mut {
            if let Err(diag) = self.check_place(receiver) {
                let diag = if diag.help.is_none() {
                    diag.with_help(format!("`{method}` modifies its receiver, so it needs a `var`"))
                } else {
                    diag
                };
                self.error(diag);
            }
        }
        self.check_args(&format!("`{type_name}.{method}`"), span, &m.sig.params, args);
        let mut operands: Vec<(bool, &Expr)> = vec![(m.recv_mode == Mode::Mut, receiver)];
        operands.extend(args.iter().map(|a| (a.mut_mark, &a.expr)));
        self.check_exclusivity(&operands);
        m.sig.ret
    }

    /// Checks argument count, types and `mut` markers against `params`.
    fn check_args(&mut self, callee: &str, span: Span, params: &[(String, Mode, Ty)], args: &[Arg]) {
        if args.len() != params.len() {
            self.error(Diag::new(
                format!(
                    "{callee} takes {} argument{}, but {} {} given",
                    params.len(),
                    if params.len() == 1 { "" } else { "s" },
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" },
                ),
                span,
            ));
        }
        for (i, arg) in args.iter().enumerate() {
            let ty = self.check_value_expr(&arg.expr);
            let Some((pname, mode, pty)) = params.get(i) else { continue };
            self.expect_type(&ty, pty, arg.expr.span);
            match (mode, arg.mut_mark) {
                (Mode::Mut, false) => self.error(
                    Diag::new(format!("parameter `{pname}` of {callee} is `mut`"), arg.expr.span)
                        .with_help("mark the argument: `mut x`"),
                ),
                (Mode::Mut, true) => {
                    if let Err(diag) = self.check_place(&arg.expr) {
                        self.error(diag);
                    }
                }
                (_, true) => self.error(
                    Diag::new(format!("parameter `{pname}` of {callee} is not `mut`"), arg.expr.span)
                        .with_help("remove `mut` from the argument"),
                ),
                _ => {}
            }
        }
    }

    /// A place borrowed with `mut` cannot be used by any other operand.
    /// Disjoint fields are fine: `swap(mut p.x, mut p.y)`.
    fn check_exclusivity(&mut self, operands: &[(bool, &Expr)]) {
        for (i, (is_mut, expr)) in operands.iter().enumerate() {
            if !is_mut {
                continue;
            }
            let Some(path) = place_path(expr) else { continue };
            for (j, (other_mut, other)) in operands.iter().enumerate() {
                let conflict = if i == j {
                    false
                } else if *other_mut {
                    // Report each pair of `mut` operands once.
                    j > i && place_path(other).is_some_and(|q| overlaps(&path, &q))
                } else {
                    reads_overlap(other, &path)
                };
                if conflict {
                    self.error(Diag::new(
                        format!("`{}` is borrowed with `mut` and also used by another argument", path.join(".")),
                        other.span,
                    ));
                }
            }
        }
    }

    fn check_builtin(&mut self, callee: &str, span: Span, args: &[Arg]) -> Ty {
        for arg in args {
            if arg.mut_mark {
                self.error(Diag::new(format!("`{callee}` does not take `mut` arguments"), arg.expr.span));
            }
        }
        if args.len() != 1 {
            self.error(Diag::new(format!("`{callee}` takes 1 argument, but {} were given", args.len()), span));
            for arg in args {
                self.check_value_expr(&arg.expr);
            }
            return if callee == "panic" { Ty::Never } else { Ty::Unit };
        }
        let ty = self.check_value_expr(&args[0].expr);
        match callee {
            "print" => {
                if !matches!(ty, Ty::Int | Ty::Bool | Ty::Str | Ty::Error) {
                    self.error(Diag::new(format!("cannot print a value of type `{ty}`"), args[0].expr.span)
                        .with_help("print its fields, e.g. `print(\"{p.x}\")`"));
                }
                Ty::Unit
            }
            _ => {
                self.expect_type(&ty, &Ty::Str, args[0].expr.span);
                Ty::Never
            }
        }
    }

    fn check_struct_lit(&mut self, name: &str, fields: &[FieldInit], span: Span) -> Ty {
        let Some(info) = self.info.structs.get(name).cloned() else {
            for f in fields {
                self.check_value_expr(&f.value);
            }
            let diag = if self.info.enums.contains_key(name) {
                Diag::new(format!("`{name}` is an enum, not a struct"), span)
                    .with_help(format!("create a value with `{name}.Variant(...)`"))
            } else {
                Diag::new(format!("unknown struct `{name}`"), span)
            };
            self.error(diag);
            return Ty::Error;
        };
        let mut seen = HashSet::new();
        for f in fields {
            let ty = self.check_value_expr(&f.value);
            if !seen.insert(f.name.clone()) {
                self.error(Diag::new(format!("field `{}` is set more than once", f.name), f.span));
                continue;
            }
            match info.field(&f.name) {
                Some(expected) => self.expect_type(&ty, expected, f.value.span),
                None => self.error(Diag::new(format!("struct `{name}` has no field `{}`", f.name), f.span)),
            }
        }
        for (field, ty) in &info.fields {
            if !seen.contains(field) && !self.has_zero(ty) {
                self.error(Diag::new(
                    format!("field `{field}` must be set: type `{ty}` has no zero value"),
                    span,
                ));
            }
        }
        Ty::Struct(name.to_string())
    }

    /// Checks an `if`. As a value, it needs an `else` and matching branch types.
    fn check_if(&mut self, expr: &Expr, want_value: bool) -> Ty {
        let ExprKind::If { cond, then, otherwise } = &expr.kind else { unreachable!() };
        let cond_ty = self.check_value_expr(cond);
        self.expect_type(&cond_ty, &Ty::Bool, cond.span);

        if !want_value {
            self.check_block(then);
            match otherwise.as_deref() {
                Some(Else::Block(b)) => self.check_block(b),
                Some(Else::If(e)) => {
                    self.check_if(e, false);
                }
                None => {}
            }
            return self.record(expr, Ty::Unit);
        }

        let then_ty = self.check_value_block(then);
        let else_ty = match otherwise.as_deref() {
            Some(Else::Block(b)) => self.check_value_block(b),
            Some(Else::If(e)) => self.check_if(e, true),
            None => {
                self.error(
                    Diag::new("an `if` used as a value needs an `else` branch", expr.span)
                        .with_help("add `else { ... }` with a value of the same type"),
                );
                Ty::Error
            }
        };
        let ty = unify(&then_ty, &else_ty).unwrap_or_else(|| {
            self.error(Diag::new(format!("`if` branches have different types: `{then_ty}` and `{else_ty}`"), expr.span));
            Ty::Error
        });
        self.record(expr, ty)
    }

    /// Checks a `match`: patterns against the scrutinee type, exhaustiveness,
    /// unreachable arms and (as a value) matching arm types.
    fn check_match(&mut self, expr: &Expr, want_value: bool) -> Ty {
        let ExprKind::Match { scrutinee, arms } = &expr.kind else { unreachable!() };
        let scrut_ty = self.check_value_expr(scrutinee);
        let enum_info = match &scrut_ty {
            Ty::Enum(name) => Some(self.info.enums[name].clone()),
            _ => None,
        };
        let matchable = matches!(scrut_ty, Ty::Int | Ty::Bool | Ty::Str | Ty::Enum(_) | Ty::Error);
        if !matchable {
            self.error(Diag::new(format!("cannot match on a value of type `{scrut_ty}`"), scrutinee.span)
                .with_help("`match` works on enums, `int`, `bool` and `str`"));
        }

        let mut covered_variants: HashSet<usize> = HashSet::new();
        let mut covered_literals: Vec<String> = Vec::new();
        let mut has_wildcard = false;
        let mut result: Option<Ty> = None;

        for arm in arms {
            let exhausted = has_wildcard
                || enum_info.as_ref().is_some_and(|e| covered_variants.len() == e.variants.len())
                || (scrut_ty == Ty::Bool && covered_literals.len() == 2);
            if exhausted {
                self.error(Diag::new("this arm is unreachable", arm.pattern.span)
                    .with_help("the arms above already cover every case"));
            }

            self.scopes.push(HashMap::new());
            self.check_pattern(&arm.pattern, &scrut_ty, enum_info.as_ref(), matchable,
                &mut covered_variants, &mut covered_literals, &mut has_wildcard);

            let arm_ty = match (&arm.body, want_value) {
                (ArmBody::Expr(e), true) => self.check_value_expr(e),
                (ArmBody::Block(b), true) => self.check_value_block(b),
                (ArmBody::Expr(e), false) => {
                    self.check_stmt_expr(e, false);
                    Ty::Unit
                }
                (ArmBody::Block(b), false) => {
                    self.check_block(b);
                    Ty::Unit
                }
            };
            self.scopes.pop();

            if want_value {
                result = Some(match &result {
                    None => arm_ty,
                    Some(prev) => unify(prev, &arm_ty).unwrap_or_else(|| {
                        self.error(Diag::new(
                            format!("`match` arms have different types: `{prev}` and `{arm_ty}`"),
                            arm.pattern.span,
                        ));
                        Ty::Error
                    }),
                });
            }
        }

        if matchable && !scrut_ty.is_error() && !has_wildcard {
            let missing: Vec<String> = match (&enum_info, &scrut_ty) {
                (Some(e), _) => e
                    .variants
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !covered_variants.contains(i))
                    .map(|(_, v)| format!("`{}`", v.name))
                    .collect(),
                (None, Ty::Bool) => ["true", "false"]
                    .iter()
                    .filter(|b| !covered_literals.contains(&b.to_string()))
                    .map(|b| format!("`{b}`"))
                    .collect(),
                _ => vec!["`_`".to_string()],
            };
            if !missing.is_empty() {
                self.error(
                    Diag::new(format!("`match` does not cover every case: missing {}", missing.join(", ")), expr.span)
                        .with_help("add the missing arms, or a final `_ => ...` arm"),
                );
            }
        }
        if arms.is_empty() {
            return self.record(expr, Ty::Error);
        }
        let ty = if want_value { result.unwrap_or(Ty::Error) } else { Ty::Unit };
        self.record(expr, ty)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_pattern(
        &mut self,
        pattern: &Pattern,
        scrut_ty: &Ty,
        enum_info: Option<&EnumInfo>,
        matchable: bool,
        covered_variants: &mut HashSet<usize>,
        covered_literals: &mut Vec<String>,
        has_wildcard: &mut bool,
    ) {
        let mut literal = |checker: &mut Checker, key: String, ty: Ty| {
            if !scrut_ty.is_error() && *scrut_ty != ty {
                if matchable {
                    checker.error(Diag::new(format!("expected a `{scrut_ty}` pattern, found `{ty}`"), pattern.span));
                }
            } else if covered_literals.contains(&key) {
                checker.error(Diag::new("this arm is unreachable", pattern.span)
                    .with_help("an earlier arm already matches this value"));
            } else {
                covered_literals.push(key);
            }
        };
        match &pattern.kind {
            PatternKind::Wildcard => *has_wildcard = true,
            PatternKind::Int(v) => literal(self, v.to_string(), Ty::Int),
            PatternKind::Bool(b) => literal(self, b.to_string(), Ty::Bool),
            PatternKind::Str(s) => literal(self, format!("{s:?}"), Ty::Str),
            PatternKind::Variant { name, bindings } => {
                let is_binding = bindings.is_none()
                    && name.starts_with(|c: char| c.is_ascii_lowercase())
                    && !enum_info.is_some_and(|e| e.variant(name).is_some());
                if is_binding {
                    // `n => ...` reads like a catch-all binding, which Lu does not have.
                    self.error(
                        Diag::new(format!("`{name}` is not a pattern"), pattern.span)
                            .with_help("use `_` to match any value; names can only bind fields inside a variant pattern"),
                    );
                    if name != "_" {
                        self.declare_local(name, pattern.span, Local { ty: scrut_ty.clone(), kind: LocalKind::MatchBinding });
                    }
                    *has_wildcard = true; // avoid a second "missing `_`" error
                    return;
                }
                let Some(info) = enum_info else {
                    if !scrut_ty.is_error() && matchable {
                        self.error(Diag::new(format!("expected a `{scrut_ty}` pattern, found variant `{name}`"), pattern.span));
                    }
                    self.declare_bindings(bindings, &[]);
                    return;
                };
                let enum_name = scrut_ty.type_name().unwrap_or("").to_string();
                let Some((index, variant)) = info.variant(name) else {
                    self.error(Diag::new(format!("enum `{enum_name}` has no variant `{name}`"), pattern.span));
                    self.declare_bindings(bindings, &[]);
                    return;
                };
                if !covered_variants.insert(index) {
                    self.error(Diag::new("this arm is unreachable", pattern.span)
                        .with_help(format!("an earlier arm already matches `{name}`")));
                }
                let fields = variant.fields.clone();
                match bindings {
                    None if !fields.is_empty() => {
                        let blanks = vec!["_"; fields.len()].join(", ");
                        self.error(Diag::new(format!("variant `{name}` has {} field{}", fields.len(), if fields.len() == 1 { "" } else { "s" }), pattern.span)
                            .with_help(format!("bind or ignore them: `{name}({blanks})`")));
                    }
                    Some(_) if fields.is_empty() => {
                        self.error(Diag::new(format!("variant `{name}` has no fields"), pattern.span)
                            .with_help(format!("write `{name}` without parentheses")));
                    }
                    Some(b) if b.len() != fields.len() => {
                        self.error(Diag::new(
                            format!("variant `{name}` has {} field{}, but the pattern has {}", fields.len(), if fields.len() == 1 { "" } else { "s" }, b.len()),
                            pattern.span,
                        ));
                    }
                    _ => {}
                }
                let types: Vec<Ty> = fields.into_iter().map(|(_, t)| t).collect();
                self.declare_bindings(bindings, &types);
            }
        }
    }

    fn declare_bindings(&mut self, bindings: &Option<Vec<(String, Span)>>, types: &[Ty]) {
        let Some(bindings) = bindings else { return };
        for (i, (name, span)) in bindings.iter().enumerate() {
            if name == "_" {
                continue;
            }
            let ty = types.get(i).cloned().unwrap_or(Ty::Error);
            self.declare_local(name, *span, Local { ty, kind: LocalKind::MatchBinding });
        }
    }
}

// ------------------------------------------------------------- free helpers

/// The path of a place: `p.pos.x` is `["p", "pos", "x"]`.
fn place_path(expr: &Expr) -> Option<Vec<&str>> {
    match &expr.kind {
        ExprKind::Ident(name) => Some(vec![name.as_str()]),
        ExprKind::Field(base, field, _) => {
            let mut path = place_path(base)?;
            path.push(field);
            Some(path)
        }
        _ => None,
    }
}

/// Two places overlap when one is a prefix of the other (`p` and `p.x`).
fn overlaps(a: &[&str], b: &[&str]) -> bool {
    a.iter().zip(b).all(|(x, y)| x == y)
}

/// Whether `expr` reads any place that overlaps `path`.
fn reads_overlap(expr: &Expr, path: &[&str]) -> bool {
    if let Some(place) = place_path(expr) {
        return overlaps(&place, path);
    }
    match &expr.kind {
        ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::Ident(_) => false,
        ExprKind::Field(base, ..) | ExprKind::Unary(_, base) => reads_overlap(base, path),
        ExprKind::Binary(_, l, r) => reads_overlap(l, path) || reads_overlap(r, path),
        ExprKind::Call { args, .. } => args.iter().any(|a| reads_overlap(&a.expr, path)),
        ExprKind::MethodCall { receiver, args, .. } => {
            reads_overlap(receiver, path) || args.iter().any(|a| reads_overlap(&a.expr, path))
        }
        ExprKind::StructLit { fields, .. } => fields.iter().any(|f| reads_overlap(&f.value, path)),
        ExprKind::Str(segments) => segments.iter().any(|s| match s {
            StrSegment::Expr(e) => reads_overlap(e, path),
            StrSegment::Text(_) => false,
        }),
        // Conservative: any mention of the root variable counts.
        ExprKind::If { .. } | ExprKind::Match { .. } => mentions(expr, path[0]),
    }
}

/// Whether `expr` refers to the variable `name` anywhere.
fn mentions(expr: &Expr, name: &str) -> bool {
    match &expr.kind {
        ExprKind::Ident(n) => n == name,
        ExprKind::Int(_) | ExprKind::Bool(_) => false,
        ExprKind::Str(segments) => segments.iter().any(|s| match s {
            StrSegment::Expr(e) => mentions(e, name),
            StrSegment::Text(_) => false,
        }),
        ExprKind::Unary(_, e) | ExprKind::Field(e, ..) => mentions(e, name),
        ExprKind::Binary(_, l, r) => mentions(l, name) || mentions(r, name),
        ExprKind::Call { args, .. } => args.iter().any(|a| mentions(&a.expr, name)),
        ExprKind::MethodCall { receiver, args, .. } => {
            mentions(receiver, name) || args.iter().any(|a| mentions(&a.expr, name))
        }
        ExprKind::StructLit { fields, .. } => fields.iter().any(|f| mentions(&f.value, name)),
        ExprKind::If { cond, then, otherwise } => {
            mentions(cond, name)
                || block_mentions(then, name)
                || match otherwise.as_deref() {
                    Some(Else::Block(b)) => block_mentions(b, name),
                    Some(Else::If(e)) => mentions(e, name),
                    None => false,
                }
        }
        ExprKind::Match { scrutinee, arms } => {
            mentions(scrutinee, name)
                || arms.iter().any(|arm| {
                    // A binding with the same name shadows the variable in this arm.
                    let shadowed = matches!(&arm.pattern.kind, PatternKind::Variant { bindings: Some(b), .. }
                        if b.iter().any(|(n, _)| n == name));
                    !shadowed
                        && match &arm.body {
                            ArmBody::Expr(e) => mentions(e, name),
                            ArmBody::Block(b) => block_mentions(b, name),
                        }
                })
        }
    }
}

fn block_mentions(block: &Block, name: &str) -> bool {
    for stmt in &block.stmts {
        if stmt_mentions(stmt, name) {
            return true;
        }
        // After `let name = ...`, later statements refer to the new variable.
        if matches!(stmt, Stmt::Let { name: declared, .. } if declared == name) {
            return false;
        }
    }
    false
}

fn stmt_mentions(stmt: &Stmt, name: &str) -> bool {
    match stmt {
        Stmt::Let { value, .. } => mentions(value, name),
        Stmt::Assign { target, value, .. } => mentions(target, name) || mentions(value, name),
        Stmt::Expr(e) | Stmt::Return(Some(e), _) => mentions(e, name),
        Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => false,
        Stmt::For(f) => {
            let in_header = match &f.kind {
                ForKind::Infinite => false,
                ForKind::Cond(c) => mentions(c, name),
                ForKind::Range { start, end, .. } => mentions(start, name) || mentions(end, name),
            };
            let shadowed = matches!(&f.kind, ForKind::Range { var, .. } if var == name);
            in_header || (!shadowed && block_mentions(&f.body, name))
        }
    }
}

/// Whether control can never reach the end of `block`.
pub fn block_diverges(block: &Block) -> bool {
    block.stmts.iter().any(stmt_diverges)
}

fn stmt_diverges(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Return(..) => true,
        Stmt::Expr(e) => expr_diverges(e),
        Stmt::For(f) => matches!(f.kind, ForKind::Infinite) && !block_breaks(&f.body),
        _ => false,
    }
}

fn expr_diverges(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Call { callee, .. } => callee == "panic",
        ExprKind::If { then, otherwise: Some(otherwise), .. } => {
            block_diverges(then)
                && match otherwise.as_ref() {
                    Else::Block(b) => block_diverges(b),
                    Else::If(e) => expr_diverges(e),
                }
        }
        // The checker guarantees that a `match` is exhaustive.
        ExprKind::Match { arms, .. } => {
            !arms.is_empty()
                && arms.iter().all(|arm| match &arm.body {
                    ArmBody::Expr(e) => expr_diverges(e),
                    ArmBody::Block(b) => block_diverges(b),
                })
        }
        _ => false,
    }
}

/// Whether `block` contains a `break` for the enclosing loop.
fn block_breaks(block: &Block) -> bool {
    block.stmts.iter().any(|stmt| match stmt {
        Stmt::Break(_) => true,
        Stmt::For(_) => false, // a nested loop owns its own breaks (none are allowed in headers)
        Stmt::Let { value, .. } => expr_breaks(value),
        Stmt::Assign { target, value, .. } => expr_breaks(target) || expr_breaks(value),
        Stmt::Expr(e) => expr_breaks(e),
        Stmt::Return(Some(e), _) => expr_breaks(e),
        Stmt::Return(None, _) | Stmt::Continue(_) => false,
    })
}

fn expr_breaks(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::If { cond, then, otherwise } => {
            expr_breaks(cond)
                || block_breaks(then)
                || match otherwise.as_deref() {
                    Some(Else::Block(b)) => block_breaks(b),
                    Some(Else::If(e)) => expr_breaks(e),
                    None => false,
                }
        }
        ExprKind::Match { scrutinee, arms } => {
            expr_breaks(scrutinee)
                || arms.iter().any(|arm| match &arm.body {
                    ArmBody::Expr(e) => expr_breaks(e),
                    ArmBody::Block(b) => block_breaks(b),
                })
        }
        ExprKind::Unary(_, e) | ExprKind::Field(e, ..) => expr_breaks(e),
        ExprKind::Binary(_, l, r) => expr_breaks(l) || expr_breaks(r),
        ExprKind::Call { args, .. } => args.iter().any(|a| expr_breaks(&a.expr)),
        ExprKind::MethodCall { receiver, args, .. } => {
            expr_breaks(receiver) || args.iter().any(|a| expr_breaks(&a.expr))
        }
        ExprKind::StructLit { fields, .. } => fields.iter().any(|f| expr_breaks(&f.value)),
        ExprKind::Str(segments) => segments.iter().any(|s| match s {
            StrSegment::Expr(e) => expr_breaks(e),
            StrSegment::Text(_) => false,
        }),
        ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::Ident(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;

    fn errors(src: &str) -> Vec<String> {
        let program = parse(src).expect("parse");
        match check(&program) {
            Ok(_) => Vec::new(),
            Err(diags) => diags.into_iter().map(|d| d.message).collect(),
        }
    }

    #[test]
    fn accepts_valid_program() {
        let src = "struct P {\n x: int\n}\nfn sq(n: int) -> int { return n * n }\nfn main() {\n var p = P{ x: 2 }\n p.x = sq(p.x)\n print(\"{p.x}\")\n}";
        assert_eq!(errors(src), Vec::<String>::new());
    }

    #[test]
    fn rejects_assignment_to_let() {
        let errs = errors("fn main() {\n let x = 1\n x = 2\n}");
        assert_eq!(errs, vec!["cannot modify `x`"]);
    }

    #[test]
    fn requires_mut_marker() {
        let errs = errors("fn inc(n: mut int) { n += 1 }\nfn main() {\n var x = 1\n inc(x)\n}");
        assert_eq!(errs, vec!["parameter `n` of `inc` is `mut`"]);
    }

    #[test]
    fn enforces_exclusivity() {
        let errs = errors("fn f(a: mut int, b: int) { }\nfn main() {\n var x = 1\n f(mut x, x)\n}");
        assert_eq!(errs, vec!["`x` is borrowed with `mut` and also used by another argument"]);
    }

    #[test]
    fn detects_missing_return() {
        let errs = errors("fn f(a: int) -> int {\n if a > 0 { return 1 }\n}\nfn main() { }");
        assert_eq!(errs, vec!["function `f` may finish without returning a `int`"]);
    }

    #[test]
    fn if_else_both_returning_is_fine() {
        let errs = errors("fn f(a: int) -> int {\n if a > 0 { return 1 } else { return 2 }\n}\nfn main() { }");
        assert!(errs.is_empty(), "{errs:?}");
    }

    #[test]
    fn if_value_needs_else_and_same_types() {
        let errs = errors("fn main() {\n let a = if true { 1 }\n let b = if true { 1 } else { \"x\" }\n}");
        assert_eq!(
            errs,
            vec![
                "an `if` used as a value needs an `else` branch",
                "`if` branches have different types: `int` and `str`",
            ]
        );
    }

    #[test]
    fn rejects_recursive_struct() {
        let errs = errors("struct Node {\n next: Node\n}\nfn main() { }");
        assert_eq!(errs, vec!["struct `Node` contains itself"]);
    }

    #[test]
    fn orders_types_by_containment() {
        let program = parse("struct A {\n b: B\n}\nstruct B {\n x: int\n}\nfn main() { }").unwrap();
        let info = check(&program).unwrap();
        assert_eq!(info.type_order, vec!["B", "A"]);
    }

    #[test]
    fn boxes_recursive_enum_fields() {
        let src = "struct Wrap {\n t: Tree\n}\nenum Tree {\n Leaf\n Node(left: Tree, value: int, inner: Wrap)\n}\nfn main() { }";
        let info = check(&parse(src).unwrap()).unwrap();
        assert_eq!(info.enums["Tree"].variants[1].boxed, vec![true, false, true]);
        assert_eq!(info.type_order, vec!["Tree", "Wrap"]);
    }

    #[test]
    fn match_must_be_exhaustive() {
        let src = "enum C {\n Red\n Green\n Blue\n}\nfn main() {\n let c = C.Red\n match c {\n Red => print(1)\n }\n}";
        assert_eq!(errors(src), vec!["`match` does not cover every case: missing `Green`, `Blue`"]);
    }

    #[test]
    fn match_reports_unreachable_arms() {
        let src = "fn main() {\n match 1 {\n _ => print(1)\n 2 => print(2)\n }\n}";
        assert_eq!(errors(src), vec!["this arm is unreachable"]);
    }

    #[test]
    fn match_as_value_diverges_for_missing_return() {
        let src = "enum S {\n A\n B\n}\nfn f(s: S) -> int {\n match s {\n A => return 1\n B => panic(\"no\")\n }\n}\nfn main() { }";
        assert!(errors(src).is_empty());
    }
}
