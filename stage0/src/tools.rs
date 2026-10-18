//! Tools and capabilities (SPEC §10) become ordinary declarations before
//! checking:
//!
//! - `ai.tool(f)`, for a function `f(a: A, b: B) -> R`, becomes a call of
//!   `f__tool() -> Tool`, built from a struct `f__args { a: A, b: B }` (the
//!   tool's input, documented by the parameter comments) and `f__run(input:
//!   Json) -> str!`, which decodes the input and runs `f` with its
//!   capabilities (none without a `uses` clause).
//! - A function with a `uses` clause gets `f__guard`, which runs it with its
//!   capabilities: every call of `f`, and `f` used as a value, go through it.
//!
//! Generated declarations get offsets in a source file of their own.

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::diag::{Diag, Span};

/// What the expansion did, for the next phases and `luc0 caps`.
pub struct Expansion {
    /// How many generated offsets it used.
    pub used: usize,
    /// The functions whose effects must be checked: the ones with a `uses`
    /// clause and the tools, with what they may do.
    pub limited: Vec<Limited>,
}

pub struct Limited {
    pub name: String,
    pub span: Span,
    pub caps: Vec<Capability>,
    pub is_tool: bool,
}

/// Whether a program needs `std/ai`.
pub fn uses_ai(program: &Program) -> bool {
    program.items.iter().any(|item| matches!(item, Item::Import { path, .. } if path == "std/ai" || path == "std/ai/mock"))
}

/// A capability as the runtime reads it: `net:*.example.org`, `exit`...
fn encode(cap: &Capability) -> String {
    match &cap.arg {
        Some(arg) => format!("{}:{arg}", cap.kind),
        None => cap.kind.clone(),
    }
}

/// `net("*.example.org")`, for messages and `luc0 caps`.
pub fn show(cap: &Capability) -> String {
    match &cap.arg {
        Some(arg) => format!("{}({arg:?})", cap.kind),
        None => cap.kind.clone(),
    }
}

/// Expands `ai.tool(f)` and `uses`. Generated declarations get offsets
/// starting at `generated`, one byte each.
pub fn expand(program: &mut Program, generated: usize) -> Result<Expansion, Vec<Diag>> {
    let mut gen = Gen { next_id: max_id(program) + 1, next_offset: generated, diags: Vec::new() };
    let functions: HashMap<String, FnDecl> = program
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Fn(f) if f.receiver.is_none() => Some((f.name.clone(), f.clone())),
            _ => None,
        })
        .collect();

    // Capabilities: only on plain functions in stage0.
    let mut guarded: Vec<String> = Vec::new();
    for item in &program.items {
        let Item::Fn(f) = item else { continue };
        let Some(caps) = &f.uses else { continue };
        if f.receiver.is_some() || !f.type_params.is_empty() {
            gen.diags.push(Diag::new("`uses` is only supported on functions that are not methods or generic, in Lu0", f.name_span));
            continue;
        }
        for cap in caps {
            gen.check_capability(cap);
        }
        guarded.push(f.name.clone());
    }

    // `ai.tool(f)` everywhere; calls and values of guarded functions go through the guard.
    let ai_imported = program.items.iter().any(|i| matches!(i, Item::Import { path, .. } if path == "std/ai"));
    let mut tools: Vec<String> = Vec::new();
    let guarded_set: HashSet<String> = guarded.iter().cloned().collect();
    for item in &mut program.items {
        let Item::Fn(f) = item else { continue };
        let mut params: HashSet<String> = f.params.iter().map(|p| p.name.clone()).collect();
        params.extend(f.receiver.iter().map(|r| r.name.clone()));
        let mut rewrite = |e: &mut Expr, gen: &mut Gen, scopes: &Scopes| {
            let locals = Locals(scopes);
            let span = e.span;
            match &mut e.kind {
                ExprKind::MethodCall { receiver, method, args, .. }
                    if ai_imported && method == "tool" && matches!(&receiver.kind, ExprKind::Ident(m) if m == "ai" && !locals.contains(m)) =>
                {
                    // The argument was visited first: a guarded function is already `f__guard`.
                    let target = match args.as_slice() {
                        [Arg { mut_mark: false, expr: Expr { kind: ExprKind::Ident(name), .. } }] => {
                            let name = name.strip_suffix("__guard").filter(|n| guarded_set.contains(*n)).unwrap_or(name);
                            (functions.contains_key(name) && !locals.contains(name)).then(|| name.to_string())
                        }
                        _ => None,
                    };
                    match target {
                        Some(name) => {
                            if !tools.contains(&name) {
                                tools.push(name.clone());
                            }
                            *e = gen.call(&format!("{name}__tool"), Vec::new(), Vec::new(), span);
                        }
                        None => gen.diags.push(
                            Diag::new("`ai.tool` takes the name of a function declared with `fn`", span)
                                .with_help("write `ai.tool(search_web)`"),
                        ),
                    }
                }
                ExprKind::Call { callee, .. } if guarded_set.contains(callee.as_str()) && !locals.contains(callee.as_str()) => {
                    *callee = format!("{callee}__guard");
                }
                ExprKind::Ident(name) if guarded_set.contains(name.as_str()) && !locals.contains(name.as_str()) => {
                    *name = format!("{name}__guard");
                }
                _ => {}
            }
        };
        let mut scopes = vec![params];
        rewrite_block(&mut f.body, &mut gen, &mut scopes, &mut rewrite);
    }

    let mut items = Vec::new();
    let mut limited = Vec::new();
    for name in &tools {
        let f = &functions[name];
        gen.tool(f, &mut items);
        limited.push(Limited { name: name.clone(), span: f.name_span, caps: f.uses.clone().unwrap_or_default(), is_tool: true });
    }
    for name in &guarded {
        let f = &functions[name];
        gen.guard(f, &mut items);
        if !tools.contains(name) {
            limited.push(Limited { name: name.clone(), span: f.name_span, caps: f.uses.clone().unwrap_or_default(), is_tool: false });
        }
    }
    program.items.extend(items);
    if gen.diags.is_empty() {
        Ok(Expansion { used: gen.next_offset - generated, limited })
    } else {
        Err(gen.diags)
    }
}

struct Gen {
    next_id: NodeId,
    next_offset: usize,
    diags: Vec<Diag>,
}

impl Gen {
    fn id(&mut self) -> NodeId {
        self.next_id += 1;
        self.next_id
    }

    /// A span of its own, for a generated declaration.
    fn fresh_span(&mut self) -> Span {
        self.next_offset += 1;
        Span::new(self.next_offset - 1, self.next_offset - 1)
    }

    fn expr(&mut self, kind: ExprKind, span: Span) -> Expr {
        Expr { id: self.id(), kind, span }
    }

    fn ident(&mut self, name: &str, span: Span) -> Expr {
        self.expr(ExprKind::Ident(name.to_string()), span)
    }

    fn call(&mut self, callee: &str, type_args: Vec<TypeExpr>, args: Vec<Expr>, span: Span) -> Expr {
        let args = args.into_iter().map(|expr| Arg { mut_mark: false, expr }).collect();
        self.expr(ExprKind::Call { callee: callee.to_string(), callee_span: span, type_args, args }, span)
    }

    fn string(&mut self, text: &str, span: Span) -> Expr {
        self.expr(ExprKind::Str(vec![StrSegment::Text(text.to_string())]), span)
    }

    fn named(name: &str, span: Span) -> TypeExpr {
        TypeExpr { kind: TypeKind::Named(name.to_string()), span }
    }

    fn param(&mut self, name: &str, mode: Mode, ty: TypeExpr) -> Param {
        Param { name: name.to_string(), doc: None, mode, ty, span: self.fresh_span() }
    }

    fn function(&mut self, name: String, params: Vec<Param>, ret: Option<TypeExpr>, stmts: Vec<Stmt>, span: Span) -> Item {
        Item::Fn(FnDecl {
            name,
            name_span: self.fresh_span(),
            doc: None,
            uses: None,
            type_params: Vec::new(),
            receiver: None,
            params,
            ret,
            body: Block { stmts, span },
        })
    }

    fn let_(&mut self, name: &str, value: Expr) -> Stmt {
        Stmt::Let { name: name.to_string(), name_span: self.fresh_span(), mutable: false, ty: None, value }
    }

    fn check_capability(&mut self, cap: &Capability) {
        let needs_arg = match cap.kind.as_str() {
            "net" | "fs.read" | "fs.write" | "env" => true,
            "exit" => false,
            other => {
                self.diags.push(Diag::new(format!("unknown capability `{other}`"), cap.span)
                    .with_help("the capabilities are `net(\"host\")`, `fs.read(\"dir\")`, `fs.write(\"dir\")`, `env(\"NAME\")` and `exit`"));
                return;
            }
        };
        match (&cap.arg, needs_arg) {
            (None, true) => self.diags.push(Diag::new(format!("`{}` needs what it allows: `{}(\"...\")`", cap.kind, cap.kind), cap.span)),
            (Some(_), false) => self.diags.push(Diag::new(format!("`{}` takes no argument", cap.kind), cap.span)),
            (Some(arg), true) if arg.is_empty() => self.diags.push(Diag::new(format!("`{}` needs a non-empty argument", cap.kind), cap.span)),
            _ => {}
        }
    }

    /// `ai__caps_push("f", [...])`: the start of a run of `f` with its capabilities.
    fn push_caps(&mut self, f: &FnDecl, span: Span) -> Stmt {
        let name = self.string(&f.name, span);
        let caps: Vec<Expr> = f.uses.iter().flatten().map(|c| self.string(&encode(c), span)).collect();
        let caps = self.expr(ExprKind::List(caps), span);
        Stmt::Expr(self.call("ai__caps_push", Vec::new(), vec![name, caps], span))
    }

    fn pop_caps(&mut self, span: Span) -> Stmt {
        Stmt::Expr(self.call("ai__caps_pop", Vec::new(), Vec::new(), span))
    }

    /// Calls `f` with `args` between pushing and popping its capabilities,
    /// keeping its result in `r` when it has one.
    fn limited_call(&mut self, f: &FnDecl, args: Vec<Arg>, span: Span, stmts: &mut Vec<Stmt>) {
        stmts.push(self.push_caps(f, span));
        let call = self.expr(ExprKind::Call { callee: f.name.clone(), callee_span: span, type_args: Vec::new(), args }, span);
        if f.ret.is_some() {
            stmts.push(self.let_("r", call));
        } else {
            stmts.push(Stmt::Expr(call));
        }
        stmts.push(self.pop_caps(span));
    }

    // ------------------------------------------------------------- tools

    fn tool(&mut self, f: &FnDecl, items: &mut Vec<Item>) {
        let span = f.name_span;
        let name = &f.name;
        let Some(doc) = &f.doc else {
            self.diags.push(Diag::new(format!("`{name}` needs a `///` comment to be a tool"), span)
                .with_help("the model reads it to decide when to call the tool"));
            return;
        };
        if !f.type_params.is_empty() {
            self.diags.push(Diag::new("a generic function cannot be a tool", span));
            return;
        }
        if let Some(p) = f.params.iter().find(|p| p.mode == Mode::Mut) {
            self.diags.push(Diag::new(format!("the parameters of a tool cannot be `mut`: `{}`", p.name), p.span));
            return;
        }
        let args = format!("{name}__args");
        items.push(Item::Struct(StructDecl {
            name: args.clone(),
            name_span: self.fresh_span(),
            doc: None,
            type_params: Vec::new(),
            is_copy: false,
            fields: f.params.iter().map(|p| FieldDecl { name: p.name.clone(), doc: p.doc.clone(), ty: p.ty.clone(), span: p.span }).collect(),
        }));

        // f__run(input: Json) -> str!
        let input = self.param("input", Mode::Read, Self::named("Json", span));
        let text = {
            let input_ref = self.ident("input", span);
            self.expr(ExprKind::MethodCall { receiver: Box::new(input_ref), method: "text".into(), method_span: span, args: Vec::new() }, span)
        };
        let decoded = self.call("ai__from_json", vec![Self::named(&args, span)], vec![text], span);
        let decoded = self.expr(ExprKind::Propagate(Box::new(decoded)), span);
        let mut stmts = vec![self.let_("a", decoded)];
        let call_args: Vec<Arg> = f
            .params
            .iter()
            .map(|p| {
                let a = self.ident("a", span);
                Arg { mut_mark: false, expr: self.expr(ExprKind::Field(Box::new(a), p.name.clone(), span), span) }
            })
            .collect();
        // The tool runs with its capabilities: none without a `uses` clause.
        self.limited_call(f, call_args, span, &mut stmts);
        let ret_span = f.ret.as_ref().map_or(span, |r| r.span);
        let r = self.ident("r", ret_span);
        match f.ret.as_ref().map(|r| &r.kind) {
            None => {
                let null = self.string("null", span);
                stmts.push(Stmt::Return(Some(null), span));
            }
            Some(TypeKind::Result(None, _)) => {
                let checked = self.expr(ExprKind::Propagate(Box::new(r)), ret_span);
                stmts.push(Stmt::Expr(checked));
                let null = self.string("null", span);
                stmts.push(Stmt::Return(Some(null), span));
            }
            Some(TypeKind::Result(Some(_), _)) => {
                let checked = self.expr(ExprKind::Propagate(Box::new(r)), ret_span);
                let encoded = self.call("ai__to_json", Vec::new(), vec![checked], ret_span);
                stmts.push(Stmt::Return(Some(encoded), span));
            }
            Some(_) => {
                let encoded = self.call("ai__to_json", Vec::new(), vec![r], ret_span);
                stmts.push(Stmt::Return(Some(encoded), span));
            }
        }
        let fallible = TypeExpr { kind: TypeKind::Result(Some(Box::new(Self::named("str", span))), None), span };
        items.push(self.function(format!("{name}__run"), vec![input], Some(fallible), stmts, f.body.span));

        // f__tool() -> Tool
        let schema = self.call("ai__json_schema", vec![Self::named(&args, span)], Vec::new(), span);
        let spec_fields = vec![("name", self.string(name, span)), ("description", self.string(doc, span)), ("schema", schema)];
        let spec = self.struct_lit("ToolSpec", spec_fields, span);
        let run = self.ident(&format!("{name}__run"), span);
        let tool = self.struct_lit("Tool", vec![("spec", spec), ("run", run)], span);
        items.push(self.function(format!("{name}__tool"), Vec::new(), Some(Self::named("Tool", span)), vec![Stmt::Return(Some(tool), span)], span));
    }

    fn struct_lit(&mut self, name: &str, fields: Vec<(&str, Expr)>, span: Span) -> Expr {
        let fields = fields.into_iter().map(|(n, value)| FieldInit { name: n.to_string(), value, span }).collect();
        self.expr(ExprKind::StructLit { name: name.to_string(), type_args: Vec::new(), fields }, span)
    }

    // ------------------------------------------------------------ guards

    /// `f__guard`, with the parameters and result of `f`, which runs `f`
    /// with its capabilities.
    fn guard(&mut self, f: &FnDecl, items: &mut Vec<Item>) {
        let span = f.name_span;
        let params: Vec<Param> = f.params.iter().map(|p| self.param(&p.name, p.mode, p.ty.clone())).collect();
        // `mut` arguments are passed on as `mut`.
        let args: Vec<Arg> = f.params.iter().map(|p| Arg { mut_mark: p.mode == Mode::Mut, expr: self.ident(&p.name, span) }).collect();
        let mut stmts = Vec::new();
        self.limited_call(f, args, span, &mut stmts);
        if f.ret.is_some() {
            let r = self.ident("r", span);
            stmts.push(Stmt::Return(Some(r), span));
        }
        let guard = self.function(format!("{}__guard", f.name), params, f.ret.clone(), stmts, f.body.span);
        items.push(guard);
    }
}

/// The variables visible at a point, innermost scope last.
type Scopes = Vec<HashSet<String>>;

/// Whether a name is a local variable where it is used.
struct Locals<'s>(&'s Scopes);

impl Locals<'_> {
    fn contains(&self, name: &str) -> bool {
        self.0.iter().any(|s| s.contains(name))
    }
}

type Visit<'v> = dyn FnMut(&mut Expr, &mut Gen, &Scopes) + 'v;

/// Applies `f` to every expression of a block, children first, with the
/// variables declared before it in scope.
fn rewrite_block(block: &mut Block, gen: &mut Gen, scopes: &mut Scopes, f: &mut Visit) {
    scopes.push(HashSet::new());
    for stmt in &mut block.stmts {
        match stmt {
            Stmt::Let { name, value, .. } => {
                rewrite(value, gen, scopes, f);
                scopes.last_mut().unwrap().insert(name.clone());
            }
            Stmt::Assign { target, value, .. } => {
                rewrite(target, gen, scopes, f);
                rewrite(value, gen, scopes, f);
            }
            Stmt::Expr(e) => rewrite(e, gen, scopes, f),
            Stmt::Return(Some(e), _) => rewrite(e, gen, scopes, f),
            Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => {}
            Stmt::For(l) => {
                let mut declared = HashSet::new();
                match &mut l.kind {
                    ForKind::Infinite => {}
                    ForKind::Cond(c) => rewrite(c, gen, scopes, f),
                    ForKind::Range { var, start, end, .. } => {
                        rewrite(start, gen, scopes, f);
                        rewrite(end, gen, scopes, f);
                        declared.insert(var.clone());
                    }
                    ForKind::Each { var, iter, .. } => {
                        rewrite(iter, gen, scopes, f);
                        declared.insert(var.clone());
                    }
                }
                scoped(declared, &mut l.body, gen, scopes, f);
            }
        }
    }
    scopes.pop();
}

/// A block with some names declared just for it.
fn scoped(names: HashSet<String>, block: &mut Block, gen: &mut Gen, scopes: &mut Scopes, f: &mut Visit) {
    scopes.push(names);
    rewrite_block(block, gen, scopes, f);
    scopes.pop();
}

fn names<'n>(names: impl IntoIterator<Item = &'n String>) -> HashSet<String> {
    names.into_iter().cloned().collect()
}

fn rewrite(e: &mut Expr, gen: &mut Gen, scopes: &mut Scopes, f: &mut Visit) {
    match &mut e.kind {
        ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::None | ExprKind::Ident(_) | ExprKind::TypePath(..) => {}
        ExprKind::Str(segments) => {
            for s in segments {
                if let StrSegment::Expr(x) = s {
                    rewrite(x, gen, scopes, f);
                }
            }
        }
        ExprKind::List(items) => items.iter_mut().for_each(|x| rewrite(x, gen, scopes, f)),
        ExprKind::Map(entries) => {
            for (k, v) in entries {
                rewrite(k, gen, scopes, f);
                rewrite(v, gen, scopes, f);
            }
        }
        ExprKind::Propagate(x) | ExprKind::Unary(_, x) | ExprKind::Recv(x) | ExprKind::Field(x, ..) => rewrite(x, gen, scopes, f),
        ExprKind::Or { value, binding, handler } => {
            rewrite(value, gen, scopes, f);
            match handler {
                OrHandler::Value(x) => rewrite(x, gen, scopes, f),
                OrHandler::Block(b) => scoped(names(binding.iter().map(|(n, _)| n)), b, gen, scopes, f),
            }
        }
        ExprKind::TryCatch { body, binding, handler } => {
            rewrite_block(body, gen, scopes, f);
            scoped(names([&binding.0]), handler, gen, scopes, f);
        }
        ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) => {
            rewrite(a, gen, scopes, f);
            rewrite(b, gen, scopes, f);
        }
        ExprKind::Send { chan, value } => {
            rewrite(chan, gen, scopes, f);
            rewrite(value, gen, scopes, f);
        }
        ExprKind::Call { args, .. } => args.iter_mut().for_each(|a| rewrite(&mut a.expr, gen, scopes, f)),
        ExprKind::MethodCall { receiver, args, .. } => {
            rewrite(receiver, gen, scopes, f);
            args.iter_mut().for_each(|a| rewrite(&mut a.expr, gen, scopes, f));
        }
        ExprKind::Match { scrutinee, arms } => {
            rewrite(scrutinee, gen, scopes, f);
            for arm in arms {
                let bound = match &arm.pattern.kind {
                    PatternKind::Variant { bindings: Some(b), .. } => names(b.iter().map(|(n, _)| n)),
                    _ => HashSet::new(),
                };
                scopes.push(bound);
                match &mut arm.body {
                    ArmBody::Expr(x) => rewrite(x, gen, scopes, f),
                    ArmBody::Block(b) => rewrite_block(b, gen, scopes, f),
                }
                scopes.pop();
            }
        }
        ExprKind::StructLit { fields, .. } => fields.iter_mut().for_each(|x| rewrite(&mut x.value, gen, scopes, f)),
        ExprKind::If { binding, cond, then, otherwise } => {
            rewrite(cond, gen, scopes, f);
            scoped(names(binding.iter().map(|(n, _)| n)), then, gen, scopes, f);
            match otherwise.as_deref_mut() {
                Some(Else::Block(b)) => rewrite_block(b, gen, scopes, f),
                Some(Else::If(x)) => rewrite(x, gen, scopes, f),
                None => {}
            }
        }
        ExprKind::Closure(c) | ExprKind::Spawn(c) => {
            let params = names(c.params.iter().map(|p| &p.name));
            scoped(params, &mut c.body, gen, scopes, f);
        }
        ExprKind::ChanNew { cap, .. } => {
            if let Some(c) = cap {
                rewrite(c, gen, scopes, f);
            }
        }
        ExprKind::Select(arms) => {
            for arm in arms {
                let mut bound = HashSet::new();
                match &mut arm.kind {
                    SelectKind::Recv { binding, chan } => {
                        rewrite(chan, gen, scopes, f);
                        bound.extend(binding.iter().map(|(n, _)| n.clone()));
                    }
                    SelectKind::Send { chan, value } => {
                        rewrite(chan, gen, scopes, f);
                        rewrite(value, gen, scopes, f);
                    }
                    SelectKind::After(ms) => rewrite(ms, gen, scopes, f),
                }
                scopes.push(bound);
                match &mut arm.body {
                    ArmBody::Expr(x) => rewrite(x, gen, scopes, f),
                    ArmBody::Block(b) => rewrite_block(b, gen, scopes, f),
                }
                scopes.pop();
            }
        }
        ExprKind::Scope(b) => rewrite_block(b, gen, scopes, f),
    }
    f(e, gen, scopes);
}

/// The largest node id of a program, so generated nodes get new ones.
fn max_id(program: &Program) -> NodeId {
    fn block(b: &Block, m: &mut NodeId) {
        for s in &b.stmts {
            stmt(s, m);
        }
    }
    fn stmt(s: &Stmt, m: &mut NodeId) {
        match s {
            Stmt::Let { value, .. } => expr(value, m),
            Stmt::Assign { target, value, .. } => {
                expr(target, m);
                expr(value, m);
            }
            Stmt::Expr(e) => expr(e, m),
            Stmt::Return(Some(e), _) => expr(e, m),
            Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => {}
            Stmt::For(f) => {
                match &f.kind {
                    ForKind::Infinite => {}
                    ForKind::Cond(c) => expr(c, m),
                    ForKind::Range { start, end, .. } => {
                        expr(start, m);
                        expr(end, m);
                    }
                    ForKind::Each { iter, .. } => expr(iter, m),
                }
                block(&f.body, m);
            }
        }
    }
    fn expr(e: &Expr, m: &mut NodeId) {
        *m = (*m).max(e.id);
        match &e.kind {
            ExprKind::Str(segments) => segments.iter().for_each(|s| {
                if let StrSegment::Expr(x) = s {
                    expr(x, m)
                }
            }),
            ExprKind::List(items) => items.iter().for_each(|x| expr(x, m)),
            ExprKind::Map(entries) => entries.iter().for_each(|(k, v)| {
                expr(k, m);
                expr(v, m)
            }),
            ExprKind::Propagate(x) | ExprKind::Unary(_, x) | ExprKind::Recv(x) | ExprKind::Field(x, ..) => expr(x, m),
            ExprKind::Or { value, handler, .. } => {
                expr(value, m);
                match handler {
                    OrHandler::Value(x) => expr(x, m),
                    OrHandler::Block(b) => block(b, m),
                }
            }
            ExprKind::TryCatch { body, handler, .. } => {
                block(body, m);
                block(handler, m);
            }
            ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) => {
                expr(a, m);
                expr(b, m);
            }
            ExprKind::Send { chan, value } => {
                expr(chan, m);
                expr(value, m);
            }
            ExprKind::Call { args, .. } => args.iter().for_each(|a| expr(&a.expr, m)),
            ExprKind::MethodCall { receiver, args, .. } => {
                expr(receiver, m);
                args.iter().for_each(|a| expr(&a.expr, m));
            }
            ExprKind::Match { scrutinee, arms } => {
                expr(scrutinee, m);
                for arm in arms {
                    match &arm.body {
                        ArmBody::Expr(x) => expr(x, m),
                        ArmBody::Block(b) => block(b, m),
                    }
                }
            }
            ExprKind::StructLit { fields, .. } => fields.iter().for_each(|f| expr(&f.value, m)),
            ExprKind::If { cond, then, otherwise, .. } => {
                expr(cond, m);
                block(then, m);
                match otherwise.as_deref() {
                    Some(Else::Block(b)) => block(b, m),
                    Some(Else::If(x)) => expr(x, m),
                    None => {}
                }
            }
            ExprKind::Closure(c) | ExprKind::Spawn(c) => block(&c.body, m),
            ExprKind::ChanNew { cap: Some(c), .. } => expr(c, m),
            ExprKind::Select(arms) => {
                for arm in arms {
                    match &arm.kind {
                        SelectKind::Recv { chan, .. } => expr(chan, m),
                        SelectKind::Send { chan, value } => {
                            expr(chan, m);
                            expr(value, m);
                        }
                        SelectKind::After(ms) => expr(ms, m),
                    }
                    match &arm.body {
                        ArmBody::Expr(x) => expr(x, m),
                        ArmBody::Block(b) => block(b, m),
                    }
                }
            }
            ExprKind::Scope(b) => block(b, m),
            _ => {}
        }
    }
    let mut m = 0;
    for item in &program.items {
        match item {
            Item::Fn(f) => block(&f.body, &mut m),
            Item::Const(c) => expr(&c.value, &mut m),
            _ => {}
        }
    }
    m
}
