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
            Ty::Struct(name) => write!(f, "{name}"),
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
    /// be used as one (only `if` branches may diverge, see `check_if`).
    fn fits(&self, expected: &Ty) -> bool {
        self == expected || self.is_error() || expected.is_error()
    }
}

#[derive(Debug, Clone)]
pub struct FnSig {
    pub params: Vec<(String, Mode, Ty)>,
    pub ret: Ty,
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

/// Everything later phases need to know about a checked program.
#[derive(Debug, Default)]
pub struct Info {
    pub expr_types: HashMap<NodeId, Ty>,
    pub structs: HashMap<String, StructInfo>,
    /// Structs ordered so that every struct comes after the structs it contains.
    pub struct_order: Vec<String>,
    pub fns: HashMap<String, FnSig>,
    pub consts: HashMap<String, Ty>,
}

impl Info {
    pub fn ty(&self, expr: &Expr) -> &Ty {
        self.expr_types.get(&expr.id).unwrap_or(&Ty::Error)
    }
}

const BUILTINS: [&str; 2] = ["print", "panic"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalKind {
    Let,
    Var,
    Param(Mode),
    LoopVar,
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

        // Struct names first, so field and parameter types can refer to any struct.
        for item in &program.items {
            if let Item::Struct(s) = item {
                declare(self, &s.name, s.name_span);
                self.info.structs.insert(s.name.clone(), StructInfo { fields: Vec::new(), is_copy: s.is_copy });
            }
        }
        for item in &program.items {
            match item {
                Item::Struct(s) => self.collect_struct(s),
                Item::Fn(f) => {
                    declare(self, &f.name, f.name_span);
                    let sig = self.fn_sig(f);
                    self.info.fns.insert(f.name.clone(), sig);
                }
                Item::Const(c) => declare(self, &c.name, c.name_span),
            }
        }
        self.order_structs(program);

        match program.items.iter().find_map(|i| match i {
            Item::Fn(f) if f.name == "main" => Some(f),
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
                        .with_help("Lu0 S1 supports `int`, `bool`, `str` and structs"),
                );
                Ty::Error
            }
            name if self.info.structs.contains_key(name) => Ty::Struct(name.to_string()),
            name => {
                self.error(Diag::new(format!("unknown type `{name}`"), ty.span));
                Ty::Error
            }
        }
    }

    fn collect_struct(&mut self, s: &StructDecl) {
        let mut fields: Vec<(String, Ty)> = Vec::new();
        for field in &s.fields {
            let ty = self.resolve_type(&field.ty);
            if fields.iter().any(|(n, _)| n == &field.name) {
                self.error(Diag::new(format!("field `{}` is declared more than once", field.name), field.span));
                continue;
            }
            fields.push((field.name.clone(), ty));
        }
        if s.is_copy {
            for (field, decl) in fields.iter().zip(&s.fields) {
                let is_copy = match &field.1 {
                    Ty::Int | Ty::Bool | Ty::Error => true,
                    Ty::Struct(name) => self.declared_copy(name),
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

    fn declared_copy(&self, name: &str) -> bool {
        self.info.structs.get(name).map(|s| s.is_copy).unwrap_or(false)
    }

    /// Topologically sorts structs by containment and rejects recursive ones.
    fn order_structs(&mut self, program: &Program) {
        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            Visiting,
            Done,
        }
        fn visit(
            name: &str,
            info: &Info,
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
            for (_, ty) in &info.structs[name].fields {
                if let Ty::Struct(inner) = ty {
                    visit(inner, info, marks, order, cycle);
                }
            }
            marks.insert(name.to_string(), Mark::Done);
            order.push(name.to_string());
        }

        let spans: HashMap<&str, Span> = program
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Struct(s) => Some((s.name.as_str(), s.name_span)),
                _ => None,
            })
            .collect();
        let mut marks = HashMap::new();
        let mut order = Vec::new();
        for item in &program.items {
            if let Item::Struct(s) = item {
                let mut cycle = None;
                visit(&s.name, &self.info, &mut marks, &mut order, &mut cycle);
                if let Some(name) = cycle {
                    self.error(
                        Diag::new(format!("struct `{name}` contains itself"), spans[name.as_str()])
                            .with_help("recursive types are not supported in Lu0 S1"),
                    );
                }
            }
        }
        self.info.struct_order = order;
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
        let sig = self.info.fns[&f.name].clone();
        self.ret = sig.ret.clone();
        self.scopes.push(HashMap::new());
        for (name, mode, ty) in &sig.params {
            self.scopes
                .last_mut()
                .unwrap()
                .insert(name.clone(), Local { ty: ty.clone(), kind: LocalKind::Param(*mode) });
        }
        self.check_block(&f.body);
        self.scopes.pop();

        if sig.ret != Ty::Unit && !sig.ret.is_error() && !block_diverges(&f.body) {
            self.error(
                Diag::new(format!("function `{}` may finish without returning a `{}`", f.name, sig.ret), f.name_span)
                    .with_help("add a `return` at the end of the function"),
            );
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
            Stmt::Assign { target, op, value, .. } => self.check_assign(target, *op, value),
            Stmt::Expr(e) => match &e.kind {
                ExprKind::If { .. } => {
                    self.check_if(e, false);
                }
                ExprKind::Call { .. } => {
                    self.check_expr(e);
                }
                _ => {
                    self.check_expr(e);
                    self.error(
                        Diag::new("the result of this expression is unused", e.span)
                            .with_help("assign it with `let`, or remove it"),
                    );
                }
            },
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
                        _ => format!("declare it with `var {name}` instead of `let {name}`"),
                    };
                    Err(Diag::new(format!("cannot modify `{name}`"), expr.span).with_help(help))
                }
                None if self.info.consts.contains_key(name) => {
                    Err(Diag::new(format!("cannot modify the constant `{name}`"), expr.span))
                }
                None => Ok(()), // already reported as undeclared
            },
            ExprKind::Field(base, ..) => self.check_place(base),
            _ => Err(Diag::new("this expression cannot be modified", expr.span)),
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
        if matches!(expr.kind, ExprKind::If { .. }) {
            self.check_if(expr, true)
        } else {
            self.check_expr(expr)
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
                let base_ty = self.check_value_expr(base);
                match &base_ty {
                    Ty::Struct(name) => match self.info.structs[name].field(field) {
                        Some(ty) => ty.clone(),
                        None => {
                            self.error(Diag::new(format!("struct `{name}` has no field `{field}`"), *field_span));
                            Ty::Error
                        }
                    },
                    Ty::Error => Ty::Error,
                    other => {
                        self.error(Diag::new(format!("type `{other}` has no fields"), *field_span));
                        Ty::Error
                    }
                }
            }
            ExprKind::StructLit { name, fields } => self.check_struct_lit(name, fields, expr.span),
            ExprKind::If { .. } => self.check_if(expr, true),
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
        } else {
            Diag::new(format!("`{name}` is not declared"), span)
        };
        self.error(diag);
        Ty::Error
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
                if l != r || !matches!(l, Ty::Int | Ty::Bool | Ty::Str) {
                    mismatch(self);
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
            } else {
                Diag::new(format!("function `{callee}` is not declared"), callee_span)
            };
            self.error(diag);
            return Ty::Error;
        };

        if args.len() != sig.params.len() {
            self.error(Diag::new(
                format!(
                    "`{callee}` takes {} argument{}, but {} {} given",
                    sig.params.len(),
                    if sig.params.len() == 1 { "" } else { "s" },
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" },
                ),
                callee_span,
            ));
        }

        for (i, arg) in args.iter().enumerate() {
            let ty = self.check_value_expr(&arg.expr);
            let Some((pname, mode, pty)) = sig.params.get(i) else { continue };
            self.expect_type(&ty, pty, arg.expr.span);
            match (mode, arg.mut_mark) {
                (Mode::Mut, false) => self.error(
                    Diag::new(format!("parameter `{pname}` of `{callee}` is `mut`"), arg.expr.span)
                        .with_help("mark the argument: `mut x`"),
                ),
                (Mode::Mut, true) => {
                    if let Err(diag) = self.check_place(&arg.expr) {
                        self.error(diag);
                    }
                }
                (_, true) => self.error(Diag::new(
                    format!("parameter `{pname}` of `{callee}` is not `mut`"),
                    arg.expr.span,
                )
                .with_help("remove `mut` from the argument")),
                _ => {}
            }
        }
        self.check_exclusivity(args);
        sig.ret
    }

    /// A place borrowed with `mut` cannot be used by any other argument.
    /// Disjoint fields are fine: `swap(mut p.x, mut p.y)`.
    fn check_exclusivity(&mut self, args: &[Arg]) {
        for (i, arg) in args.iter().enumerate() {
            if !arg.mut_mark {
                continue;
            }
            let Some(path) = place_path(&arg.expr) else { continue };
            for (j, other) in args.iter().enumerate() {
                let conflict = if i == j {
                    false
                } else if other.mut_mark {
                    // Report each pair of `mut` arguments once.
                    j > i && place_path(&other.expr).is_some_and(|q| overlaps(&path, &q))
                } else {
                    reads_overlap(&other.expr, &path)
                };
                if conflict {
                    self.error(Diag::new(
                        format!("`{}` is borrowed with `mut` and also used by another argument", path.join(".")),
                        other.expr.span,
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
            self.error(Diag::new(format!("unknown struct `{name}`"), span));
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
        let ty = match (&then_ty, &else_ty) {
            (Ty::Never, other) | (other, Ty::Never) => other.clone(),
            (Ty::Error, _) | (_, Ty::Error) => Ty::Error,
            (a, b) if a == b => a.clone(),
            (a, b) => {
                self.error(Diag::new(format!("`if` branches have different types: `{a}` and `{b}`"), expr.span));
                Ty::Error
            }
        };
        self.record(expr, ty)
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
        ExprKind::StructLit { fields, .. } => fields.iter().any(|f| reads_overlap(&f.value, path)),
        ExprKind::Str(segments) => segments.iter().any(|s| match s {
            StrSegment::Expr(e) => reads_overlap(e, path),
            StrSegment::Text(_) => false,
        }),
        // Conservative: any mention of the root variable counts.
        ExprKind::If { .. } => mentions(expr, path[0]),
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
    }
}

fn block_mentions(block: &Block, name: &str) -> bool {
    block.stmts.iter().any(|stmt| match stmt {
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
            in_header || block_mentions(&f.body, name)
        }
    })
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
        _ => false,
    }
}

/// Whether `block` contains a `break` for the enclosing loop.
fn block_breaks(block: &Block) -> bool {
    block.stmts.iter().any(|stmt| match stmt {
        Stmt::Break(_) => true,
        Stmt::For(_) => false, // a nested loop owns its own breaks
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
        ExprKind::Unary(_, e) | ExprKind::Field(e, ..) => expr_breaks(e),
        ExprKind::Binary(_, l, r) => expr_breaks(l) || expr_breaks(r),
        ExprKind::Call { args, .. } => args.iter().any(|a| expr_breaks(&a.expr)),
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
    fn orders_structs_by_containment() {
        let program = parse("struct A {\n b: B\n}\nstruct B {\n x: int\n}\nfn main() { }").unwrap();
        let info = check(&program).unwrap();
        assert_eq!(info.struct_order, vec!["B", "A"]);
    }
}
