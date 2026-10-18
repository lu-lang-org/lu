//! Tools and agents (SPEC §10) become ordinary declarations before checking:
//!
//! - `tool f(a: A, b: B) -> R { ... }` stays the function `f`, plus a struct
//!   `f__args { a: A, b: B }` (the tool's input, documented by the parameter
//!   comments), `f__run(input: Json) -> str!` (decodes the input, calls `f`
//!   and encodes its result) and `f__tool() -> Tool` (what an agent lists).
//! - `agent Name -> T { model: ..., ... }` becomes `Name__agent(model,
//!   instructions, tools, max_turns) -> Agent[T]`, whose optional arguments
//!   override the declared fields. `Name` used as a value calls it with none,
//!   and `Name{ model: m }` with the fields given.
//!
//! The generated code uses the types of `std/ai`, which is part of the
//! program whenever it has tools or agents.

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::diag::{Diag, Span};

/// The agent fields, in the order of the parameters of `Name__agent`.
const AGENT_FIELDS: [&str; 4] = ["model", "instructions", "tools", "max_turns"];

/// Whether a program needs `std/ai`.
pub fn uses_ai(program: &Program) -> bool {
    program.items.iter().any(|item| match item {
        Item::Fn(f) => f.is_tool,
        Item::Agent(_) => true,
        Item::Import { path, .. } => path == "std/ai" || path == "std/ai/mock",
        _ => false,
    })
}

/// Expands tools and agents. Generated bindings get offsets starting at
/// `generated`, one byte each; returns how many it used.
pub fn expand(program: &mut Program, generated: usize) -> Result<usize, Vec<Diag>> {
    let functions = program.items.iter().filter_map(|i| match i {
        Item::Fn(f) if !f.is_tool && f.receiver.is_none() => Some(f.name.clone()),
        _ => None,
    }).collect();
    let mut gen = Gen { next_id: max_id(program) + 1, next_offset: generated, start: generated, diags: Vec::new(), functions };
    let tools: HashSet<String> = program.items.iter().filter_map(|i| match i {
        Item::Fn(f) if f.is_tool => Some(f.name.clone()),
        _ => None,
    }).collect();
    let agents: HashMap<String, Span> = program.items.iter().filter_map(|i| match i {
        Item::Agent(a) => Some((a.name.clone(), a.name_span)),
        _ => None,
    }).collect();

    // Names of everything else, which a tool or an agent cannot reuse.
    let mut taken: HashSet<String> = program.items.iter().filter_map(|i| match i {
        Item::Fn(f) if !f.is_tool && f.receiver.is_none() => Some(f.name.clone()),
        Item::Struct(s) => Some(s.name.clone()),
        Item::Enum(e) => Some(e.name.clone()),
        Item::Interface(i) => Some(i.name.clone()),
        Item::Const(c) => Some(c.name.clone()),
        _ => None,
    }).collect();
    let mut items = Vec::new();
    for item in std::mem::take(&mut program.items) {
        match item {
            Item::Fn(f) if f.is_tool => {
                if taken.insert(f.name.clone()) {
                    gen.tool(&f, &mut items);
                } else {
                    gen.diags.push(Diag::new(format!("`{}` is declared more than once", f.name), f.name_span));
                }
                items.push(Item::Fn(f));
            }
            Item::Agent(a) => {
                if taken.insert(a.name.clone()) {
                    gen.agent(a, &tools, &mut items);
                } else {
                    gen.diags.push(Diag::new(format!("`{}` is declared more than once", a.name), a.name_span));
                }
            }
            other => items.push(other),
        }
    }
    // Uses of agent names, everywhere but where a local variable has the name.
    for item in &mut items {
        let Item::Fn(f) = item else { continue };
        let mut locals: HashSet<String> = f.params.iter().map(|p| p.name.clone()).collect();
        locals.extend(f.receiver.iter().map(|r| r.name.clone()));
        local_names(&f.body, &mut locals);
        let visible: HashMap<String, Span> = agents.iter().filter(|(n, _)| !locals.contains(*n)).map(|(n, s)| (n.clone(), *s)).collect();
        gen.block(&mut f.body, &visible, &tools);
    }
    program.items = items;
    if gen.diags.is_empty() {
        Ok(gen.next_offset - gen.start)
    } else {
        Err(gen.diags)
    }
}

struct Gen {
    next_id: NodeId,
    next_offset: usize,
    start: usize,
    diags: Vec<Diag>,
    /// Functions that are not tools, which `tools: [...]` cannot list.
    functions: HashSet<String>,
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

    fn function(&mut self, name: String, params: Vec<Param>, ret: TypeExpr, stmts: Vec<Stmt>, span: Span) -> Item {
        Item::Fn(FnDecl {
            name,
            name_span: self.fresh_span(),
            doc: None,
            is_tool: false,
            type_params: Vec::new(),
            receiver: None,
            params,
            ret: Some(ret),
            body: Block { stmts, span },
        })
    }

    // ------------------------------------------------------------- tools

    fn tool(&mut self, f: &FnDecl, items: &mut Vec<Item>) {
        let span = f.name_span;
        let name = &f.name;
        let Some(doc) = &f.doc else {
            self.diags.push(Diag::new(format!("the tool `{name}` needs a `///` comment"), span)
                .with_help("the model reads it to decide when to call the tool"));
            return;
        };
        if f.receiver.is_some() || !f.type_params.is_empty() {
            self.diags.push(Diag::new("a tool cannot be a method or generic", span));
            return;
        }
        if let Some(p) = f.params.iter().find(|p| p.mode == Mode::Mut) {
            self.diags.push(Diag::new(format!("tool parameters cannot be `mut`: `{}`", p.name), p.span));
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
        let a_span = self.fresh_span();
        let text = {
            let input_ref = self.ident("input", span);
            self.expr(ExprKind::MethodCall { receiver: Box::new(input_ref), method: "text".into(), method_span: span, args: Vec::new() }, span)
        };
        let decoded = self.call("ai__from_json", vec![Self::named(&args, span)], vec![text], span);
        let decoded = self.expr(ExprKind::Propagate(Box::new(decoded)), span);
        let mut stmts = vec![Stmt::Let { name: "a".into(), name_span: a_span, mutable: false, ty: None, value: decoded }];
        let call_args: Vec<Expr> = f
            .params
            .iter()
            .map(|p| {
                let a = self.ident("a", span);
                self.expr(ExprKind::Field(Box::new(a), p.name.clone(), span), span)
            })
            .collect();
        let call = self.call(name, Vec::new(), call_args, span);
        let ret_span = f.ret.as_ref().map_or(span, |r| r.span);
        match f.ret.as_ref().map(|r| &r.kind) {
            None => {
                stmts.push(Stmt::Expr(call));
                let null = self.string("null", span);
                stmts.push(Stmt::Return(Some(null), span));
            }
            Some(TypeKind::Result(None, _)) => {
                let checked = self.expr(ExprKind::Propagate(Box::new(call)), ret_span);
                stmts.push(Stmt::Expr(checked));
                let null = self.string("null", span);
                stmts.push(Stmt::Return(Some(null), span));
            }
            Some(TypeKind::Result(Some(_), _)) => {
                let checked = self.expr(ExprKind::Propagate(Box::new(call)), ret_span);
                let encoded = self.call("ai__to_json", Vec::new(), vec![checked], ret_span);
                stmts.push(Stmt::Return(Some(encoded), span));
            }
            Some(_) => {
                let encoded = self.call("ai__to_json", Vec::new(), vec![call], ret_span);
                stmts.push(Stmt::Return(Some(encoded), span));
            }
        }
        let fallible = TypeExpr { kind: TypeKind::Result(Some(Box::new(Self::named("str", span))), None), span };
        items.push(self.function(format!("{name}__run"), vec![input], fallible, stmts, f.body.span));

        // f__tool() -> Tool
        let schema = self.call("ai__json_schema", vec![Self::named(&args, span)], Vec::new(), span);
        let spec_fields = vec![
            ("name", self.string(name, span)),
            ("description", self.string(doc, span)),
            ("schema", schema),
        ];
        let spec = self.struct_lit("ToolSpec", spec_fields, span);
        let run = self.ident(&format!("{name}__run"), span);
        let tool = self.struct_lit("Tool", vec![("spec", spec), ("run", run)], span);
        items.push(self.function(format!("{name}__tool"), Vec::new(), Self::named("Tool", span), vec![Stmt::Return(Some(tool), span)], span));
    }

    fn struct_lit(&mut self, name: &str, fields: Vec<(&str, Expr)>, span: Span) -> Expr {
        let fields = fields.into_iter().map(|(n, value)| FieldInit { name: n.to_string(), value, span }).collect();
        self.expr(ExprKind::StructLit { name: name.to_string(), type_args: Vec::new(), fields }, span)
    }

    // ------------------------------------------------------------ agents

    fn agent(&mut self, a: AgentDecl, tools: &HashSet<String>, items: &mut Vec<Item>) {
        let span = a.span;
        let output = a.output.clone().unwrap_or_else(|| Self::named("str", a.name_span));
        let mut defaults: HashMap<&str, Expr> = HashMap::new();
        for field in a.fields {
            let known = AGENT_FIELDS.iter().find(|f| **f == field.name);
            match known {
                None if field.name == "timeout" => {
                    self.diags.push(Diag::new("`timeout` is not supported in Lu0 yet", field.span));
                }
                None => {
                    self.diags.push(Diag::new(format!("agents have no field `{}`", field.name), field.span)
                        .with_help("the fields are `model`, `instructions`, `tools` and `max_turns`"));
                }
                Some(name) if defaults.contains_key(name) => {
                    self.diags.push(Diag::new(format!("the field `{name}` is set more than once"), field.span));
                }
                Some(name) => {
                    let value = self.field_value(name, field.value, tools);
                    defaults.insert(name, value);
                }
            }
        }
        for required in ["model", "instructions"] {
            if !defaults.contains_key(required) {
                self.diags.push(Diag::new(format!("the agent `{}` needs a `{required}`", a.name), a.name_span));
            }
        }
        let types = [
            TypeExpr { kind: TypeKind::Optional(Box::new(Self::named("Model", span))), span },
            TypeExpr { kind: TypeKind::Optional(Box::new(Self::named("str", span))), span },
            TypeExpr { kind: TypeKind::Optional(Box::new(TypeExpr { kind: TypeKind::List(Box::new(Self::named("Tool", span))), span })), span },
            TypeExpr { kind: TypeKind::Optional(Box::new(Self::named("int", span))), span },
        ];
        let mut params = Vec::new();
        for (name, ty) in AGENT_FIELDS.iter().zip(types) {
            let mode = if *name == "max_turns" { Mode::Read } else { Mode::Own };
            params.push(self.param(name, mode, ty));
        }
        // The output type must have a JSON form; checked here, where it is written.
        let check = self.call("ai__check_schema", vec![output.clone()], Vec::new(), output.span);
        let mut fields = Vec::new();
        for name in AGENT_FIELDS {
            let given = self.ident(name, span);
            let default = match defaults.remove(name) {
                Some(value) => value,
                None if name == "tools" => self.expr(ExprKind::List(Vec::new()), span),
                None if name == "max_turns" => self.expr(ExprKind::Int(10), span),
                None => self.expr(ExprKind::Str(vec![StrSegment::Text(String::new())]), span),
            };
            let value = self.expr(ExprKind::Binary(BinOp::Coalesce, Box::new(given), Box::new(default)), span);
            fields.push(FieldInit { name: name.to_string(), value, span });
        }
        let agent_ty = TypeExpr { kind: TypeKind::App("Agent".into(), vec![output.clone()]), span };
        let lit = self.expr(ExprKind::StructLit { name: "Agent".into(), type_args: vec![output], fields }, span);
        let stmts = vec![Stmt::Expr(check), Stmt::Return(Some(lit), span)];
        items.push(self.function(format!("{}__agent", a.name), params, agent_ty, stmts, span));
    }

    /// An agent field as written: a model name is `ai.model(name)`, and a
    /// tool name in `tools` is the tool's description.
    fn field_value(&mut self, field: &str, value: Expr, tools: &HashSet<String>) -> Expr {
        match (field, value.kind) {
            ("model", kind @ ExprKind::Str(_)) => {
                let span = value.span;
                let name = Expr { id: value.id, kind, span };
                self.call("ai__model", Vec::new(), vec![name], span)
            }
            ("tools", ExprKind::List(list)) => {
                let mut out = Vec::new();
                for item in list {
                    match &item.kind {
                        ExprKind::Ident(name) if tools.contains(name) => {
                            out.push(self.call(&format!("{name}__tool"), Vec::new(), Vec::new(), item.span));
                        }
                        ExprKind::Ident(name) if self.functions.contains(name) => {
                            self.diags.push(Diag::new(format!("`{name}` is not a tool"), item.span)
                                .with_help(format!("declare it with `tool {name}(...)` and a `///` comment")));
                        }
                        // Any other value of type `Tool`.
                        _ => out.push(item),
                    }
                }
                Expr { id: value.id, kind: ExprKind::List(out), span: value.span }
            }
            (_, kind) => Expr { id: value.id, kind, span: value.span },
        }
    }

    // ------------------------------------------------------ agent values

    fn block(&mut self, block: &mut Block, agents: &HashMap<String, Span>, tools: &HashSet<String>) {
        for stmt in &mut block.stmts {
            self.stmt(stmt, agents, tools);
        }
    }

    fn stmt(&mut self, stmt: &mut Stmt, agents: &HashMap<String, Span>, tools: &HashSet<String>) {
        match stmt {
            Stmt::Let { value, .. } => self.value(value, agents, tools),
            Stmt::Assign { target, value, .. } => {
                self.value(target, agents, tools);
                self.value(value, agents, tools);
            }
            Stmt::Expr(e) => self.value(e, agents, tools),
            Stmt::Return(value, _) => {
                if let Some(v) = value {
                    self.value(v, agents, tools);
                }
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
            Stmt::For(f) => {
                match &mut f.kind {
                    ForKind::Infinite => {}
                    ForKind::Cond(c) => self.value(c, agents, tools),
                    ForKind::Range { start, end, .. } => {
                        self.value(start, agents, tools);
                        self.value(end, agents, tools);
                    }
                    ForKind::Each { iter, .. } => self.value(iter, agents, tools),
                }
                self.block(&mut f.body, agents, tools);
            }
        }
    }

    /// Rewrites `Name` and `Name{ ... }` for agents, inside `e`.
    fn value(&mut self, e: &mut Expr, agents: &HashMap<String, Span>, tools: &HashSet<String>) {
        // Children first.
        match &mut e.kind {
            ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::None | ExprKind::Ident(_) | ExprKind::TypePath(..) => {}
            ExprKind::Str(segments) => {
                for s in segments {
                    if let StrSegment::Expr(x) = s {
                        self.value(x, agents, tools);
                    }
                }
            }
            ExprKind::List(items) => items.iter_mut().for_each(|x| self.value(x, agents, tools)),
            ExprKind::Map(entries) => {
                for (k, v) in entries {
                    self.value(k, agents, tools);
                    self.value(v, agents, tools);
                }
            }
            ExprKind::Propagate(x) | ExprKind::Unary(_, x) | ExprKind::Recv(x) => self.value(x, agents, tools),
            ExprKind::Or { value, handler, .. } => {
                self.value(value, agents, tools);
                match handler {
                    OrHandler::Value(x) => self.value(x, agents, tools),
                    OrHandler::Block(b) => self.block(b, agents, tools),
                }
            }
            ExprKind::TryCatch { body, handler, .. } => {
                self.block(body, agents, tools);
                self.block(handler, agents, tools);
            }
            ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) => {
                self.value(a, agents, tools);
                self.value(b, agents, tools);
            }
            ExprKind::Send { chan, value } => {
                self.value(chan, agents, tools);
                self.value(value, agents, tools);
            }
            ExprKind::Call { args, .. } => args.iter_mut().for_each(|a| self.value(&mut a.expr, agents, tools)),
            ExprKind::Field(base, ..) => self.value(base, agents, tools),
            ExprKind::MethodCall { receiver, args, .. } => {
                self.value(receiver, agents, tools);
                args.iter_mut().for_each(|a| self.value(&mut a.expr, agents, tools));
            }
            ExprKind::Match { scrutinee, arms } => {
                self.value(scrutinee, agents, tools);
                for arm in arms {
                    match &mut arm.body {
                        ArmBody::Expr(x) => self.value(x, agents, tools),
                        ArmBody::Block(b) => self.block(b, agents, tools),
                    }
                }
            }
            ExprKind::StructLit { fields, .. } => fields.iter_mut().for_each(|f| self.value(&mut f.value, agents, tools)),
            ExprKind::If { cond, then, otherwise, .. } => {
                self.value(cond, agents, tools);
                self.block(then, agents, tools);
                match otherwise.as_deref_mut() {
                    Some(Else::Block(b)) => self.block(b, agents, tools),
                    Some(Else::If(x)) => self.value(x, agents, tools),
                    None => {}
                }
            }
            ExprKind::Closure(c) | ExprKind::Spawn(c) => self.block(&mut c.body, agents, tools),
            ExprKind::ChanNew { cap, .. } => {
                if let Some(c) = cap {
                    self.value(c, agents, tools);
                }
            }
            ExprKind::Select(arms) => {
                for arm in arms {
                    match &mut arm.kind {
                        SelectKind::Recv { chan, .. } => self.value(chan, agents, tools),
                        SelectKind::Send { chan, value } => {
                            self.value(chan, agents, tools);
                            self.value(value, agents, tools);
                        }
                        SelectKind::After(ms) => self.value(ms, agents, tools),
                    }
                    match &mut arm.body {
                        ArmBody::Expr(x) => self.value(x, agents, tools),
                        ArmBody::Block(b) => self.block(b, agents, tools),
                    }
                }
            }
            ExprKind::Scope(b) => self.block(b, agents, tools),
        }
        // `Researcher` and `Researcher{ model: m }`.
        let span = e.span;
        match &mut e.kind {
            ExprKind::Ident(name) if agents.contains_key(name.as_str()) => {
                let callee = format!("{name}__agent");
                let args = (0..AGENT_FIELDS.len()).map(|_| self.expr(ExprKind::None, span)).collect();
                *e = self.call(&callee, Vec::new(), args, span);
            }
            ExprKind::StructLit { name, fields, .. } if agents.contains_key(name.as_str()) => {
                let callee = format!("{name}__agent");
                let mut given: HashMap<String, Expr> = HashMap::new();
                for field in std::mem::take(fields) {
                    if field.name == "timeout" {
                        self.diags.push(Diag::new("`timeout` is not supported in Lu0 yet", field.span));
                        continue;
                    }
                    if !AGENT_FIELDS.contains(&field.name.as_str()) {
                        self.diags.push(Diag::new(format!("agents have no field `{}`", field.name), field.span)
                            .with_help("the fields are `model`, `instructions`, `tools` and `max_turns`"));
                        continue;
                    }
                    if given.contains_key(&field.name) {
                        self.diags.push(Diag::new(format!("the field `{}` is set more than once", field.name), field.span));
                        continue;
                    }
                    let value = self.field_value(&field.name, field.value, tools);
                    given.insert(field.name, value);
                }
                let args = AGENT_FIELDS
                    .iter()
                    .map(|f| given.remove(*f).unwrap_or_else(|| self.expr(ExprKind::None, span)))
                    .collect();
                *e = self.call(&callee, Vec::new(), args, span);
            }
            _ => {}
        }
    }
}

/// Every name a function body declares (variables, loop variables, bindings).
fn local_names(block: &Block, out: &mut HashSet<String>) {
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let { name, value, .. } => {
                out.insert(name.clone());
                expr_names(value, out);
            }
            Stmt::Assign { target, value, .. } => {
                expr_names(target, out);
                expr_names(value, out);
            }
            Stmt::Expr(e) | Stmt::Return(Some(e), _) => expr_names(e, out),
            Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => {}
            Stmt::For(f) => {
                match &f.kind {
                    ForKind::Range { var, .. } | ForKind::Each { var, .. } => {
                        out.insert(var.clone());
                    }
                    _ => {}
                }
                local_names(&f.body, out);
            }
        }
    }
}

fn expr_names(e: &Expr, out: &mut HashSet<String>) {
    match &e.kind {
        ExprKind::If { binding, then, otherwise, .. } => {
            out.extend(binding.iter().map(|(n, _)| n.clone()));
            local_names(then, out);
            match otherwise.as_deref() {
                Some(Else::Block(b)) => local_names(b, out),
                Some(Else::If(x)) => expr_names(x, out),
                None => {}
            }
        }
        ExprKind::Match { arms, .. } => {
            for arm in arms {
                if let PatternKind::Variant { bindings: Some(b), .. } = &arm.pattern.kind {
                    out.extend(b.iter().map(|(n, _)| n.clone()));
                }
                match &arm.body {
                    ArmBody::Expr(x) => expr_names(x, out),
                    ArmBody::Block(b) => local_names(b, out),
                }
            }
        }
        ExprKind::Or { binding, handler, .. } => {
            out.extend(binding.iter().map(|(n, _)| n.clone()));
            if let OrHandler::Block(b) = handler {
                local_names(b, out);
            }
        }
        ExprKind::TryCatch { body, binding, handler } => {
            out.insert(binding.0.clone());
            local_names(body, out);
            local_names(handler, out);
        }
        ExprKind::Closure(c) | ExprKind::Spawn(c) => {
            out.extend(c.params.iter().map(|p| p.name.clone()));
            local_names(&c.body, out);
        }
        ExprKind::Select(arms) => {
            for arm in arms {
                if let SelectKind::Recv { binding: Some((n, _)), .. } = &arm.kind {
                    out.insert(n.clone());
                }
                if let ArmBody::Block(b) = &arm.body {
                    local_names(b, out);
                }
            }
        }
        ExprKind::Scope(b) => local_names(b, out),
        _ => {}
    }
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
            Item::Agent(a) => a.fields.iter().for_each(|f| expr(&f.value, &mut m)),
            _ => {}
        }
    }
    m
}
