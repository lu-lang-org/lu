//! C code generator for checked Lu0 programs.
//!
//! The output is a single GNU C11 file: the runtime header followed by the
//! program. `if` and `match` expressions use GNU statement expressions
//! (`({ ... })`), supported by both clang and gcc.
//!
//! Lu evaluates operands left to right, but C leaves the order of function
//! arguments and initializers unspecified. When an operand list contains an
//! operand with effects, every operand is first stored in a temporary, in
//! source order.
//!
//! Enums are tagged unions. Recursive enum fields hold a pointer to a heap
//! copy; the checker guarantees they are never mutated in place, so copies
//! of an enum value can safely share them.

use std::collections::HashMap;
use std::fmt::Write;

use crate::ast::*;
use crate::checker::{Info, Ty, VariantInfo};

const RUNTIME: &str = include_str!("../runtime/lu_rt.h");

pub fn generate(program: &Program, info: &Info, path: &str, src: &str) -> String {
    let mut gen = Gen {
        info,
        out: String::new(),
        indent: 0,
        scopes: Vec::new(),
        counter: 0,
        line_starts: std::iter::once(0)
            .chain(src.match_indices('\n').map(|(i, _)| i + 1))
            .collect(),
    };
    gen.program(program, path);
    gen.out
}

struct CLocal {
    c_name: String,
    /// `mut` parameters and receivers are pointers to the caller's value.
    is_ptr: bool,
}

struct Gen<'a> {
    info: &'a Info,
    out: String,
    indent: usize,
    scopes: Vec<HashMap<String, CLocal>>,
    counter: usize,
    line_starts: Vec<usize>,
}

fn c_type(ty: &Ty) -> String {
    match ty {
        Ty::Int => "int64_t".into(),
        Ty::Bool => "bool".into(),
        Ty::Str => "lu_str".into(),
        Ty::Struct(name) | Ty::Enum(name) => format!("Lu_{name}"),
        Ty::Unit | Ty::Never | Ty::Error => "void".into(),
    }
}

// Mangled names join a type name and a member name. The type name is
// length-prefixed so that underscores cannot make two names collide
// (`A_b` + `c` versus `A` + `b_c`).

fn mangle(type_name: &str, member: &str) -> String {
    format!("{}{type_name}_{member}", type_name.len())
}

fn tag(enum_name: &str, variant: &str) -> String {
    format!("LU_TAG_{}", mangle(enum_name, variant))
}

fn ctor_name(enum_name: &str, variant: &str) -> String {
    format!("lu_mk_{}", mangle(enum_name, variant))
}

fn method_name(type_name: &str, method: &str) -> String {
    format!("lu_m_{}", mangle(type_name, method))
}

fn has_value(ty: &Ty) -> bool {
    !matches!(ty, Ty::Unit | Ty::Never | Ty::Error)
}

/// Encodes bytes as a C string literal body, escaping anything unusual.
fn c_string(text: &str) -> String {
    let mut out = String::new();
    for &b in text.as_bytes() {
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'?' => out.push_str("\\?"), // avoid trigraphs
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(b as char),
            _ => {
                let _ = write!(out, "\\{b:03o}");
            }
        }
    }
    out
}

/// A C integer literal. `INT64_MIN` has no literal form in C: `-9223372036854775808`
/// is the negation of a literal that does not fit.
fn int_literal(v: i64) -> String {
    if v == i64::MIN { "INT64_MIN".to_string() } else { format!("INT64_C({v})") }
}

fn str_literal(text: &str) -> String {
    format!("LU_STR(\"{}\", {})", c_string(text), text.len())
}

/// Whether evaluating `expr` can have side effects: calls, control flow, or
/// arithmetic that may panic (the first panic must be the leftmost one).
fn has_effects(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::Ident(_) => false,
        ExprKind::Call { .. }
        | ExprKind::MethodCall { .. }
        | ExprKind::If { .. }
        | ExprKind::Match { .. }
        | ExprKind::Unary(UnOp::Neg, _) => true,
        ExprKind::Binary(BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem, ..) => true,
        ExprKind::Str(segments) => segments.iter().any(|s| match s {
            StrSegment::Expr(e) => has_effects(e),
            StrSegment::Text(_) => false,
        }),
        ExprKind::Unary(UnOp::Not, e) | ExprKind::Field(e, ..) => has_effects(e),
        ExprKind::Binary(_, l, r) => has_effects(l) || has_effects(r),
        ExprKind::StructLit { fields, .. } => fields.iter().any(|f| has_effects(&f.value)),
    }
}

impl<'a> Gen<'a> {
    // ------------------------------------------------------------- output

    fn line(&mut self, text: &str) {
        for _ in 0..self.indent {
            self.out.push_str("    ");
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    fn src_line(&self, offset: usize) -> usize {
        match self.line_starts.binary_search(&offset) {
            Ok(i) => i + 1,
            Err(i) => i,
        }
    }

    fn fresh(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{prefix}_{}", self.counter)
    }

    fn declare(&mut self, name: &str, is_ptr: bool) -> String {
        let c_name = self.fresh(&format!("l_{name}"));
        self.scopes
            .last_mut()
            .unwrap()
            .insert(name.to_string(), CLocal { c_name: c_name.clone(), is_ptr });
        c_name
    }

    fn lookup(&self, name: &str) -> Option<&CLocal> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }

    fn resolve(&self, ty: &TypeExpr) -> Ty {
        match ty.name.as_str() {
            "int" => Ty::Int,
            "bool" => Ty::Bool,
            "str" => Ty::Str,
            name if self.info.is_enum(name) => Ty::Enum(name.to_string()),
            name => Ty::Struct(name.to_string()),
        }
    }

    /// Runs `f` into a separate buffer and returns its output as one GNU
    /// statement expression: `({ ... })`.
    fn flatten(&mut self, f: impl FnOnce(&mut Self)) -> String {
        let saved_out = std::mem::take(&mut self.out);
        let saved_indent = std::mem::replace(&mut self.indent, 0);
        f(self);
        let body = std::mem::replace(&mut self.out, saved_out);
        self.indent = saved_indent;
        let flat: Vec<&str> = body.lines().map(str::trim).collect();
        format!("({{ {} }})", flat.join(" "))
    }

    // ------------------------------------------------------------ program

    fn program(&mut self, program: &Program, path: &str) {
        self.line("/* Generated by luc0, the Lu0 bootstrap compiler. Do not edit. */");
        self.line(&format!("#define LU_FILE \"{}\"", c_string(path)));
        self.out.push_str(RUNTIME);
        self.line("");

        let info = self.info;
        for name in &info.type_order {
            self.line(&format!("typedef struct Lu_{name} Lu_{name};"));
        }
        for name in &info.type_order {
            if let Some(e) = info.enums.get(name) {
                let tags: Vec<String> =
                    e.variants.iter().enumerate().map(|(i, v)| format!("{} = {i}", tag(name, &v.name))).collect();
                self.line(&format!("enum {{ {} }};", tags.join(", ")));
            }
        }
        for name in &info.type_order {
            self.type_definition(name);
        }
        self.line("");

        for name in &info.type_order {
            if let Some(e) = info.enums.get(name) {
                for v in &e.variants {
                    self.constructor(name, v);
                }
            }
        }

        for item in &program.items {
            if let Item::Const(c) = item {
                let ty = &info.consts[&c.name];
                let value = match &c.value.kind {
                    ExprKind::Int(v) => int_literal(*v),
                    ExprKind::Bool(b) => b.to_string(),
                    ExprKind::Str(segments) => {
                        let text: String = segments
                            .iter()
                            .map(|s| match s {
                                StrSegment::Text(t) => t.as_str(),
                                StrSegment::Expr(_) => "",
                            })
                            .collect();
                        format!("{{(const uint8_t *)\"{}\", {}}}", c_string(&text), text.len())
                    }
                    _ => unreachable!("checker only allows literal constants"),
                };
                self.line(&format!("static const {} lu_c_{} = {value};", c_type(ty), c.name));
            }
        }
        self.line("");

        for item in &program.items {
            if let Item::Fn(f) = item {
                let proto = self.prototype(f, false);
                self.line(&format!("{proto};"));
            }
        }
        self.line("");

        for item in &program.items {
            if let Item::Fn(f) = item {
                self.function(f);
            }
        }

        self.line("int main(void) {");
        self.line("    lu_fn_main();");
        self.line("    return 0;");
        self.line("}");
    }

    fn type_definition(&mut self, name: &str) {
        let info = self.info;
        self.line(&format!("struct Lu_{name} {{"));
        if let Some(s) = info.structs.get(name) {
            if s.fields.is_empty() {
                self.line("    char _empty;");
            }
            for (field, ty) in &s.fields {
                self.line(&format!("    {} f_{field};", c_type(ty)));
            }
        } else {
            let e = &info.enums[name];
            self.line("    int tag;");
            if e.variants.iter().any(|v| !v.fields.is_empty()) {
                self.line("    union {");
                for v in e.variants.iter().filter(|v| !v.fields.is_empty()) {
                    let members: Vec<String> = v
                        .fields
                        .iter()
                        .zip(&v.boxed)
                        .map(|((field, ty), boxed)| {
                            let star = if *boxed { " *" } else { " " };
                            format!("{}{star}f_{field};", c_type(ty))
                        })
                        .collect();
                    self.line(&format!("        struct {{ {} }} v_{};", members.join(" "), v.name));
                }
                self.line("    } u;");
            }
        }
        self.line("};");
    }

    fn constructor(&mut self, enum_name: &str, v: &VariantInfo) {
        let params: Vec<String> =
            v.fields.iter().enumerate().map(|(i, (_, ty))| format!("{} a{i}", c_type(ty))).collect();
        let params = if params.is_empty() { "void".to_string() } else { params.join(", ") };
        self.line(&format!("static Lu_{enum_name} {}({params}) {{", ctor_name(enum_name, &v.name)));
        self.line(&format!("    Lu_{enum_name} v = {{0}};"));
        self.line(&format!("    v.tag = {};", tag(enum_name, &v.name)));
        for (i, ((field, ty), boxed)) in v.fields.iter().zip(&v.boxed).enumerate() {
            let member = format!("v.u.v_{}.f_{field}", v.name);
            if *boxed {
                let t = c_type(ty);
                self.line(&format!("    {{ {t} *p = lu_alloc(sizeof *p); *p = a{i}; {member} = p; }}"));
            } else {
                self.line(&format!("    {member} = a{i};"));
            }
        }
        self.line("    return v;");
        self.line("}");
    }

    /// With `declare_params`, also registers the receiver and parameters as locals.
    fn prototype(&mut self, f: &FnDecl, declare_params: bool) -> String {
        let info = self.info;
        let mut entries: Vec<(String, Mode, Ty)> = Vec::new();
        let (c_name, sig) = match &f.receiver {
            None => (format!("lu_fn_{}", f.name), &info.fns[&f.name]),
            Some(receiver) => {
                let recv_ty = self.resolve(&receiver.ty);
                let type_name = recv_ty.type_name().unwrap().to_string();
                let m = &info.methods[&(type_name.clone(), f.name.clone())];
                entries.push((receiver.name.clone(), receiver.mode, recv_ty));
                (method_name(&type_name, &f.name), &m.sig)
            }
        };
        entries.extend(sig.params.iter().cloned());
        let mut params = Vec::new();
        for (name, mode, ty) in &entries {
            let is_ptr = *mode == Mode::Mut;
            let local = if declare_params { self.declare(name, is_ptr) } else { format!("l_{name}") };
            let star = if is_ptr { " *" } else { " " };
            params.push(format!("{}{star}{local}", c_type(ty)));
        }
        let params = if params.is_empty() { "void".to_string() } else { params.join(", ") };
        format!("static {} {c_name}({params})", c_type(&sig.ret))
    }

    fn function(&mut self, f: &FnDecl) {
        self.scopes.push(HashMap::new());
        let proto = self.prototype(f, true);
        self.line(&format!("{proto} {{"));
        self.indent += 1;
        self.stmts(&f.body.stmts);
        self.indent -= 1;
        self.line("}");
        self.line("");
        self.scopes.pop();
    }

    // --------------------------------------------------------- statements

    fn block(&mut self, block: &Block) {
        self.scopes.push(HashMap::new());
        self.indent += 1;
        self.stmts(&block.stmts);
        self.indent -= 1;
        self.scopes.pop();
    }

    fn stmts(&mut self, stmts: &[Stmt]) {
        for stmt in stmts {
            self.stmt(stmt);
        }
    }

    fn stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Let { name, ty, value, .. } => {
                let value_c = self.expr(value);
                let ty = match ty {
                    Some(t) => self.resolve(t),
                    None => self.info.ty(value).clone(),
                };
                if name == "_" || !has_value(&ty) {
                    self.line(&format!("(void)({value_c});"));
                } else {
                    let c_name = self.declare(name, false);
                    self.line(&format!("{} {c_name} = {value_c};", c_type(&ty)));
                }
            }
            Stmt::Assign { target, op, value } => {
                let place = self.expr(target);
                let value_c = self.expr(value);
                let line = self.src_line(value.span.start);
                let rhs = match op {
                    AssignOp::Set => value_c,
                    AssignOp::Add if *self.info.ty(target) == Ty::Str => {
                        format!("lu_str_concat({place}, {value_c})")
                    }
                    AssignOp::Add => format!("lu_add({place}, {value_c}, {line})"),
                    AssignOp::Sub => format!("lu_sub({place}, {value_c}, {line})"),
                    AssignOp::Mul => format!("lu_mul({place}, {value_c}, {line})"),
                    AssignOp::Div => format!("lu_div({place}, {value_c}, {line})"),
                    AssignOp::Rem => format!("lu_rem({place}, {value_c}, {line})"),
                };
                self.line(&format!("{place} = {rhs};"));
            }
            Stmt::Expr(e) => self.discard(e),
            Stmt::Return(Some(v), _) => {
                let c = self.expr(v);
                if has_value(self.info.ty(v)) {
                    self.line(&format!("return {c};"));
                } else {
                    self.line(&format!("{c};"));
                }
            }
            Stmt::Return(None, _) => self.line("return;"),
            Stmt::Break(_) => self.line("break;"),
            Stmt::Continue(_) => self.line("continue;"),
            Stmt::For(f) => self.for_stmt(f),
        }
    }

    /// Emits an expression whose value is not used.
    fn discard(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::If { .. } => self.if_stmt(e, false),
            ExprKind::Match { .. } => {
                self.line("{");
                self.indent += 1;
                self.match_chain(e, None);
                self.indent -= 1;
                self.line("}");
            }
            _ => {
                let c = self.expr(e);
                self.line(&format!("{c};"));
            }
        }
    }

    fn if_stmt(&mut self, expr: &Expr, is_else_if: bool) {
        let ExprKind::If { cond, then, otherwise } = &expr.kind else { unreachable!() };
        let cond_c = self.expr(cond);
        if is_else_if {
            // Continues the line opened by the previous `} else`.
            self.out.truncate(self.out.trim_end_matches('\n').len());
            self.out.push_str(&format!(" if ({cond_c}) {{\n"));
        } else {
            self.line(&format!("if ({cond_c}) {{"));
        }
        self.block(then);
        match otherwise.as_deref() {
            None => self.line("}"),
            Some(Else::Block(b)) => {
                self.line("} else {");
                self.block(b);
                self.line("}");
            }
            Some(Else::If(e)) => {
                self.line("} else");
                self.if_stmt(e, true);
            }
        }
    }

    fn for_stmt(&mut self, f: &ForStmt) {
        match &f.kind {
            ForKind::Infinite => {
                self.line("for (;;) {");
                self.block(&f.body);
                self.line("}");
            }
            ForKind::Cond(cond) => {
                let c = self.expr(cond);
                self.line(&format!("while ({c}) {{"));
                self.block(&f.body);
                self.line("}");
            }
            ForKind::Range { var, start, end, .. } => {
                let start_c = self.expr(start);
                let end_c = self.expr(end);
                let start_tmp = self.fresh("t_start");
                let end_tmp = self.fresh("t_end");
                self.line("{");
                self.indent += 1;
                self.line(&format!("int64_t {start_tmp} = {start_c};"));
                self.line(&format!("int64_t {end_tmp} = {end_c};"));
                self.scopes.push(HashMap::new());
                let i = self.declare(var, false);
                self.line(&format!("for (int64_t {i} = {start_tmp}; {i} < {end_tmp}; {i}++) {{"));
                self.block(&f.body);
                self.line("}");
                self.scopes.pop();
                self.indent -= 1;
                self.line("}");
            }
        }
    }

    // -------------------------------------------------------- expressions

    /// Generates operands in source order. Returns the C expressions to use
    /// and a prelude of temporaries (empty when no operand has effects).
    fn sequenced(&mut self, operands: &[&Expr]) -> (String, Vec<String>) {
        let generated: Vec<String> = operands.iter().map(|e| self.expr(e)).collect();
        if operands.len() < 2 || !operands.iter().any(|e| has_effects(e)) {
            return (String::new(), generated);
        }
        let mut prelude = String::new();
        let mut names = Vec::new();
        for (e, c) in operands.iter().zip(generated) {
            let ty = self.info.ty(e).clone();
            let tmp = self.fresh("t");
            let _ = write!(prelude, "{} {tmp} = {c}; ", c_type(&ty));
            names.push(tmp);
        }
        (prelude, names)
    }

    /// Generates call operands: `mut` ones as addresses (places have no
    /// effects), the rest in source order.
    fn call_operands(&mut self, operands: &[(bool, &Expr)]) -> (String, Vec<String>) {
        let by_value: Vec<&Expr> = operands.iter().filter(|(m, _)| !m).map(|(_, e)| *e).collect();
        let (prelude, mut values) = self.sequenced(&by_value);
        values.reverse();
        let mut cs = Vec::new();
        for (is_mut, expr) in operands {
            if *is_mut {
                cs.push(format!("&{}", self.expr(expr)));
            } else {
                cs.push(values.pop().unwrap());
            }
        }
        (prelude, cs)
    }

    fn wrap(prelude: String, body: String) -> String {
        if prelude.is_empty() {
            body
        } else {
            format!("({{ {prelude}{body}; }})")
        }
    }

    fn expr(&mut self, expr: &Expr) -> String {
        let line = self.src_line(expr.span.start);
        match &expr.kind {
            ExprKind::Int(v) => int_literal(*v),
            ExprKind::Bool(b) => b.to_string(),
            ExprKind::Str(segments) => self.string(segments),
            ExprKind::Ident(name) => match self.lookup(name) {
                Some(local) if local.is_ptr => format!("(*{})", local.c_name),
                Some(local) => local.c_name.clone(),
                None => format!("lu_c_{name}"),
            },
            ExprKind::Unary(UnOp::Neg, e) => format!("lu_neg({}, {line})", self.expr(e)),
            ExprKind::Unary(UnOp::Not, e) => format!("(!{})", self.expr(e)),
            ExprKind::Binary(op, l, r) => self.binary(*op, l, r, line),
            ExprKind::Call { callee, args, .. } => self.call(callee, args, line),
            ExprKind::Field(base, field, _) => match self.info.variant_refs.get(&expr.id) {
                Some((enum_name, index)) => {
                    let variant = &self.info.enums[enum_name].variants[*index].name;
                    format!("{}()", ctor_name(enum_name, variant))
                }
                None => format!("({}).f_{field}", self.expr(base)),
            },
            ExprKind::MethodCall { receiver, method, args, .. } => {
                if let Some((enum_name, index)) = self.info.variant_refs.get(&expr.id) {
                    let variant = self.info.enums[enum_name].variants[*index].name.clone();
                    let enum_name = enum_name.clone();
                    let operands: Vec<(bool, &Expr)> = args.iter().map(|a| (false, &a.expr)).collect();
                    let (prelude, cs) = self.call_operands(&operands);
                    return Self::wrap(prelude, format!("{}({})", ctor_name(&enum_name, &variant), cs.join(", ")));
                }
                let type_name = self.info.ty(receiver).type_name().unwrap().to_string();
                let m = &self.info.methods[&(type_name.clone(), method.clone())];
                let mut operands: Vec<(bool, &Expr)> = vec![(m.recv_mode == Mode::Mut, receiver)];
                operands.extend(args.iter().map(|a| (a.mut_mark, &a.expr)));
                let (prelude, cs) = self.call_operands(&operands);
                Self::wrap(prelude, format!("{}({})", method_name(&type_name, method), cs.join(", ")))
            }
            ExprKind::StructLit { name, fields } => {
                let values: Vec<&Expr> = fields.iter().map(|f| &f.value).collect();
                let (prelude, cs) = self.sequenced(&values);
                let inits: Vec<String> =
                    fields.iter().zip(cs).map(|(f, c)| format!(".f_{} = {c}", f.name)).collect();
                let body = if inits.is_empty() {
                    format!("((Lu_{name}){{0}})")
                } else {
                    format!("((Lu_{name}){{{}}})", inits.join(", "))
                };
                Self::wrap(prelude, body)
            }
            ExprKind::If { .. } => self.if_expr(expr),
            ExprKind::Match { .. } => self.match_expr(expr),
        }
    }

    fn binary(&mut self, op: BinOp, l: &Expr, r: &Expr, line: usize) -> String {
        if matches!(op, BinOp::And | BinOp::Or) {
            // Short-circuit: the right operand must stay unevaluated.
            let (lc, rc) = (self.expr(l), self.expr(r));
            return format!("({lc} {} {rc})", op.symbol());
        }
        let operand_ty = self.info.ty(l).clone();
        let (prelude, cs) = self.sequenced(&[l, r]);
        let (a, b) = (&cs[0], &cs[1]);
        let body = match (op, &operand_ty) {
            (BinOp::Add, Ty::Str) => format!("lu_str_concat({a}, {b})"),
            (BinOp::Add, _) => format!("lu_add({a}, {b}, {line})"),
            (BinOp::Sub, _) => format!("lu_sub({a}, {b}, {line})"),
            (BinOp::Mul, _) => format!("lu_mul({a}, {b}, {line})"),
            (BinOp::Div, _) => format!("lu_div({a}, {b}, {line})"),
            (BinOp::Rem, _) => format!("lu_rem({a}, {b}, {line})"),
            (BinOp::Eq, Ty::Str) => format!("lu_str_eq({a}, {b})"),
            (BinOp::Ne, Ty::Str) => format!("(!lu_str_eq({a}, {b}))"),
            (BinOp::Eq | BinOp::Ne, Ty::Enum(_)) => format!("(({a}).tag {} ({b}).tag)", op.symbol()),
            _ => format!("({a} {} {b})", op.symbol()),
        };
        Self::wrap(prelude, body)
    }

    fn as_str(&self, expr: &Expr, c: String) -> String {
        match self.info.ty(expr) {
            Ty::Int => format!("lu_int_to_str({c})"),
            Ty::Bool => format!("lu_bool_to_str({c})"),
            _ => c,
        }
    }

    fn string(&mut self, segments: &[StrSegment]) -> String {
        match segments {
            [] => str_literal(""),
            [StrSegment::Text(t)] => str_literal(t),
            _ => {
                let exprs: Vec<&Expr> = segments
                    .iter()
                    .filter_map(|s| match s {
                        StrSegment::Expr(e) => Some(e),
                        StrSegment::Text(_) => None,
                    })
                    .collect();
                let (prelude, cs) = self.sequenced(&exprs);
                let mut cs = cs.into_iter();
                let mut exprs = exprs.into_iter();
                let parts: Vec<String> = segments
                    .iter()
                    .map(|s| match s {
                        StrSegment::Text(t) => str_literal(t),
                        StrSegment::Expr(_) => {
                            let e = exprs.next().unwrap();
                            let c = cs.next().unwrap();
                            self.as_str(e, c)
                        }
                    })
                    .collect();
                let body = format!("lu_str_join({}, (lu_str[]){{{}}})", parts.len(), parts.join(", "));
                Self::wrap(prelude, body)
            }
        }
    }

    fn call(&mut self, callee: &str, args: &[Arg], line: usize) -> String {
        match callee {
            "print" => {
                let c = self.expr(&args[0].expr);
                let s = self.as_str(&args[0].expr, c);
                format!("lu_print({s})")
            }
            "panic" => {
                let c = self.expr(&args[0].expr);
                format!("lu_panic_str({c}, {line})")
            }
            _ => {
                let operands: Vec<(bool, &Expr)> = args.iter().map(|a| (a.mut_mark, &a.expr)).collect();
                let (prelude, cs) = self.call_operands(&operands);
                Self::wrap(prelude, format!("lu_fn_{callee}({})", cs.join(", ")))
            }
        }
    }

    /// `if` as a value: `({ T t; if (c) { ...; t = v; } else { ... } t; })`.
    fn if_expr(&mut self, expr: &Expr) -> String {
        let ty = self.info.ty(expr).clone();
        let tmp = has_value(&ty).then(|| self.fresh("t_if"));
        self.flatten(|g| {
            if let Some(tmp) = &tmp {
                g.line(&format!("{} {tmp};", c_type(&ty)));
            }
            g.if_value_chain(expr, tmp.as_deref());
            if let Some(tmp) = &tmp {
                g.line(&format!("{tmp};"));
            }
        })
    }

    fn if_value_chain(&mut self, expr: &Expr, tmp: Option<&str>) {
        let ExprKind::If { cond, then, otherwise } = &expr.kind else { unreachable!() };
        let cond_c = self.expr(cond);
        self.line(&format!("if ({cond_c}) {{"));
        self.value_block(then, tmp);
        match otherwise.as_deref() {
            Some(Else::Block(b)) => {
                self.line("} else {");
                self.value_block(b, tmp);
                self.line("}");
            }
            Some(Else::If(e)) => {
                self.line("} else {");
                self.if_value_chain(e, tmp);
                self.line("}");
            }
            None => self.line("}"),
        }
    }

    /// A block whose last expression, if any, is stored in `tmp`.
    fn value_block(&mut self, block: &Block, tmp: Option<&str>) {
        self.scopes.push(HashMap::new());
        if let Some((last, rest)) = block.stmts.split_last() {
            self.stmts(rest);
            match (last, tmp) {
                (Stmt::Expr(e), Some(tmp)) => self.assign_value(e, tmp),
                _ => self.stmt(last),
            }
        }
        self.scopes.pop();
    }

    fn assign_value(&mut self, e: &Expr, tmp: &str) {
        if has_value(self.info.ty(e)) {
            let c = self.expr(e);
            self.line(&format!("{tmp} = {c};"));
        } else {
            self.discard(e);
        }
    }

    /// `match` as a value, built on the same chain as the statement form.
    fn match_expr(&mut self, expr: &Expr) -> String {
        let ty = self.info.ty(expr).clone();
        let tmp = has_value(&ty).then(|| self.fresh("t_match"));
        self.flatten(|g| {
            if let Some(tmp) = &tmp {
                g.line(&format!("{} {tmp};", c_type(&ty)));
            }
            g.match_chain(expr, tmp.as_deref());
            if let Some(tmp) = &tmp {
                g.line(&format!("{tmp};"));
            }
        })
    }

    /// Emits `T s = scrutinee; if (<arm 1>) { ... } else if ...`. Arm values
    /// go to `tmp` when the match is used as a value.
    fn match_chain(&mut self, expr: &Expr, tmp: Option<&str>) {
        let ExprKind::Match { scrutinee, arms } = &expr.kind else { unreachable!() };
        let scrut_ty = self.info.ty(scrutinee).clone();
        let scrut_c = self.expr(scrutinee);
        let s = self.fresh("t_scrut");
        self.line(&format!("{} {s} = {scrut_c};", c_type(&scrut_ty)));

        let mut ends_with_wildcard = false;
        for (i, arm) in arms.iter().enumerate() {
            let cond = match &arm.pattern.kind {
                PatternKind::Wildcard => None,
                PatternKind::Int(v) => Some(format!("{s} == {}", int_literal(*v))),
                PatternKind::Bool(b) => Some(format!("{s} == {b}")),
                PatternKind::Str(text) => Some(format!("lu_str_eq({s}, {})", str_literal(text))),
                PatternKind::Variant { name, .. } => {
                    let enum_name = scrut_ty.type_name().unwrap();
                    Some(format!("{s}.tag == {}", tag(enum_name, name)))
                }
            };
            let opener = match (&cond, i) {
                (Some(c), 0) => format!("if ({c}) {{"),
                (Some(c), _) => format!("}} else if ({c}) {{"),
                (None, 0) => "{".to_string(),
                (None, _) => "} else {".to_string(),
            };
            ends_with_wildcard = cond.is_none();
            self.line(&opener);
            self.indent += 1;
            self.scopes.push(HashMap::new());
            self.bind_pattern(&arm.pattern, &scrut_ty, &s);
            match (&arm.body, tmp) {
                (ArmBody::Expr(e), Some(tmp)) => self.assign_value(e, tmp),
                (ArmBody::Expr(e), None) => self.discard(e),
                (ArmBody::Block(b), Some(_)) => self.value_block(b, tmp),
                (ArmBody::Block(b), None) => {
                    // `block` indents by itself.
                    self.indent -= 1;
                    self.block(b);
                    self.indent += 1;
                }
            }
            self.scopes.pop();
            self.indent -= 1;
            if ends_with_wildcard {
                break;
            }
        }
        if ends_with_wildcard {
            self.line("}");
        } else {
            let line = self.src_line(expr.span.start);
            self.line("} else {");
            self.line(&format!("    lu_panic(\"unreachable match\", {line});"));
            self.line("}");
        }
    }

    /// Declares the variables bound by a variant pattern.
    fn bind_pattern(&mut self, pattern: &Pattern, scrut_ty: &Ty, s: &str) {
        let PatternKind::Variant { name, bindings: Some(bindings) } = &pattern.kind else { return };
        let info = self.info;
        let enum_name = scrut_ty.type_name().unwrap();
        let (_, variant) = info.enums[enum_name].variant(name).unwrap();
        for ((binding, _), ((field, ty), boxed)) in bindings.iter().zip(variant.fields.iter().zip(&variant.boxed)) {
            if binding == "_" {
                continue;
            }
            let member = format!("{s}.u.v_{name}.f_{field}");
            let value = if *boxed { format!("*{member}") } else { member };
            let c_name = self.declare(binding, false);
            self.line(&format!("{} {c_name} = {value};", c_type(ty)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_c_strings() {
        assert_eq!(c_string("a\"b\\c?\n"), "a\\\"b\\\\c\\?\\n");
        assert_eq!(c_string("ñ"), "\\303\\261");
    }
}
