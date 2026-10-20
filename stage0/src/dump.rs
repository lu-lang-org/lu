//! A text form of the syntax tree, shared with the stage1 parser so the two
//! can be compared (`luc0 parse` and `lu1 parse`).
//!
//! One node per line, indented two spaces per level: a label, its
//! attributes, and its span as `@start-end`. Strings are quoted and escaped
//! like token dumps. Children follow in source order.

use crate::ast::*;
use crate::diag::Span;
use crate::lexer::escape;

pub fn program(p: &Program) -> String {
    let mut d = Dump { out: String::new(), depth: 0 };
    for item in &p.items {
        d.item(item);
    }
    d.out
}

struct Dump {
    out: String,
    depth: usize,
}

fn at(span: Span) -> String {
    format!("@{}-{}", span.start, span.end)
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", escape(text))
}

fn mode(m: Mode) -> &'static str {
    match m {
        Mode::Read => "read",
        Mode::Mut => "mut",
        Mode::Own => "own",
    }
}

impl Dump {
    fn line(&mut self, text: &str) {
        for _ in 0..self.depth {
            self.out.push_str("  ");
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    /// A line, with what `children` prints nested under it.
    fn node(&mut self, text: &str, children: impl FnOnce(&mut Self)) {
        self.line(text);
        self.depth += 1;
        children(self);
        self.depth -= 1;
    }

    fn doc(&mut self, doc: &Option<String>) {
        if let Some(d) = doc {
            self.line(&format!("doc {}", quoted(d)));
        }
    }

    fn item(&mut self, item: &Item) {
        match item {
            Item::Fn(f) => self.node(&format!("fn {} {}", f.name, at(f.name_span)), |d| {
                d.doc(&f.doc);
                if let Some(caps) = &f.uses {
                    d.node("uses", |d| {
                        for c in caps {
                            match &c.arg {
                                Some(a) => d.line(&format!("cap {} {} {}", c.kind, quoted(a), at(c.span))),
                                None => d.line(&format!("cap {} {}", c.kind, at(c.span))),
                            }
                        }
                    });
                }
                d.type_params(&f.type_params);
                if let Some(r) = &f.receiver {
                    d.node("receiver", |d| d.param(r));
                }
                for p in &f.params {
                    d.param(p);
                }
                if let Some(r) = &f.ret {
                    d.node("ret", |d| d.ty(r));
                }
                d.block(&f.body);
            }),
            Item::Struct(s) => {
                let copy = if s.is_copy { " copy" } else { "" };
                self.node(&format!("struct {}{copy} {}", s.name, at(s.name_span)), |d| {
                    d.doc(&s.doc);
                    d.type_params(&s.type_params);
                    for f in &s.fields {
                        d.field(f);
                    }
                });
            }
            Item::Enum(e) => self.node(&format!("enum {} {}", e.name, at(e.name_span)), |d| {
                d.type_params(&e.type_params);
                for v in &e.variants {
                    d.node(&format!("variant {} {}", v.name, at(v.span)), |d| {
                        for f in &v.fields {
                            d.field(f);
                        }
                    });
                }
            }),
            Item::Interface(i) => self.node(&format!("interface {} {}", i.name, at(i.name_span)), |d| {
                d.type_params(&i.type_params);
                for m in &i.methods {
                    d.node(&format!("method {} {} {}", m.name, mode(m.mode), at(m.span)), |d| {
                        for p in &m.params {
                            d.param(p);
                        }
                        if let Some(r) = &m.ret {
                            d.node("ret", |d| d.ty(r));
                        }
                    });
                }
            }),
            Item::Const(c) => self.node(&format!("const {} {}", c.name, at(c.name_span)), |d| {
                if let Some(t) = &c.ty {
                    d.ty(t);
                }
                d.expr(&c.value);
            }),
            Item::Import { path, span } => self.line(&format!("import {} {}", quoted(path), at(*span))),
        }
    }

    fn field(&mut self, f: &FieldDecl) {
        self.node(&format!("field {} {}", f.name, at(f.span)), |d| {
            d.doc(&f.doc);
            d.ty(&f.ty);
        });
    }

    fn type_params(&mut self, params: &[TypeParam]) {
        for p in params {
            self.node(&format!("tparam {} {}", p.name, at(p.span)), |d| {
                for b in &p.bounds {
                    d.ty(b);
                }
            });
        }
    }

    fn param(&mut self, p: &Param) {
        self.node(&format!("param {} {} {}", p.name, mode(p.mode), at(p.span)), |d| {
            d.doc(&p.doc);
            d.ty(&p.ty);
        });
    }

    fn ty(&mut self, t: &TypeExpr) {
        let span = at(t.span);
        match &t.kind {
            TypeKind::Named(name) => self.line(&format!("type {name} {span}")),
            TypeKind::App(name, args) => self.node(&format!("app {name} {span}"), |d| args.iter().for_each(|a| d.ty(a))),
            TypeKind::List(inner) => self.node(&format!("list {span}"), |d| d.ty(inner)),
            TypeKind::Optional(inner) => self.node(&format!("optional {span}"), |d| d.ty(inner)),
            TypeKind::Map(k, v) => self.node(&format!("map {span}"), |d| {
                d.ty(k);
                d.ty(v);
            }),
            TypeKind::Result(value, err) => self.node(&format!("result {span}"), |d| {
                if let Some(v) = value {
                    d.ty(v);
                }
                if let Some(e) = err {
                    d.node("error", |d| d.ty(e));
                }
            }),
            TypeKind::Fn(params, ret) => self.node(&format!("fntype {span}"), |d| {
                for (m, t) in params {
                    d.node(&format!("ptype {}", mode(*m)), |d| d.ty(t));
                }
                if let Some(r) = ret {
                    d.node("ret", |d| d.ty(r));
                }
            }),
        }
    }

    fn block(&mut self, b: &Block) {
        self.node(&format!("block {}", at(b.span)), |d| {
            for s in &b.stmts {
                d.stmt(s);
            }
        });
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Let { name, name_span, mutable, ty, value } => {
                let kw = if *mutable { "var" } else { "let" };
                self.node(&format!("{kw} {name} {}", at(*name_span)), |d| {
                    if let Some(t) = ty {
                        d.ty(t);
                    }
                    d.expr(value);
                });
            }
            Stmt::Assign { target, op, value } => {
                let op = match op {
                    AssignOp::Set => "=",
                    AssignOp::Add => "+=",
                    AssignOp::Sub => "-=",
                    AssignOp::Mul => "*=",
                    AssignOp::Div => "/=",
                    AssignOp::Rem => "%=",
                };
                self.node(&format!("assign {op}"), |d| {
                    d.expr(target);
                    d.expr(value);
                });
            }
            Stmt::Expr(e) => self.expr(e),
            Stmt::Return(value, span) => self.node(&format!("return {}", at(*span)), |d| {
                if let Some(v) = value {
                    d.expr(v);
                }
            }),
            Stmt::Break(span) => self.line(&format!("break {}", at(*span))),
            Stmt::Continue(span) => self.line(&format!("continue {}", at(*span))),
            Stmt::For(f) => self.node("for", |d| {
                match &f.kind {
                    ForKind::Infinite => d.line("forever"),
                    ForKind::Cond(c) => d.node("while", |d| d.expr(c)),
                    ForKind::Range { var, var_span, start, end } => d.node(&format!("range {var} {}", at(*var_span)), |d| {
                        d.expr(start);
                        d.expr(end);
                    }),
                    ForKind::Each { var, var_span, owned, iter } => {
                        let own = if *owned { " own" } else { "" };
                        d.node(&format!("each {var}{own} {}", at(*var_span)), |d| d.expr(iter));
                    }
                }
                d.block(&f.body);
            }),
        }
    }

    fn arm_body(&mut self, body: &ArmBody) {
        match body {
            ArmBody::Expr(e) => self.expr(e),
            ArmBody::Block(b) => self.block(b),
        }
    }

    fn binding(&mut self, (name, span): &(String, Span)) {
        self.line(&format!("binding {name} {}", at(*span)));
    }

    fn expr(&mut self, e: &Expr) {
        let span = at(e.span);
        match &e.kind {
            ExprKind::Int(v) => self.line(&format!("int {v} {span}")),
            ExprKind::Bool(b) => self.line(&format!("bool {b} {span}")),
            ExprKind::Str(segments) => self.node(&format!("str {span}"), |d| {
                for s in segments {
                    match s {
                        StrSegment::Text(t) => d.line(&format!("text {}", quoted(t))),
                        StrSegment::Expr(e) => d.expr(e),
                    }
                }
            }),
            ExprKind::None => self.line(&format!("none {span}")),
            ExprKind::List(items) => self.node(&format!("list {span}"), |d| items.iter().for_each(|x| d.expr(x))),
            ExprKind::Map(entries) => self.node(&format!("map {span}"), |d| {
                for (k, v) in entries {
                    d.node("entry", |d| {
                        d.expr(k);
                        d.expr(v);
                    });
                }
            }),
            ExprKind::Propagate(x) => self.node(&format!("propagate {span}"), |d| d.expr(x)),
            ExprKind::Or { value, binding, handler } => self.node(&format!("or {span}"), |d| {
                d.expr(value);
                if let Some(b) = binding {
                    d.binding(b);
                }
                match handler {
                    OrHandler::Value(x) => d.expr(x),
                    OrHandler::Block(b) => d.block(b),
                }
            }),
            ExprKind::TryCatch { body, binding, handler } => self.node(&format!("try {span}"), |d| {
                d.block(body);
                d.binding(binding);
                d.block(handler);
            }),
            ExprKind::Ident(name) => self.line(&format!("ident {name} {span}")),
            ExprKind::Index(base, index) => self.node(&format!("index {span}"), |d| {
                d.expr(base);
                d.expr(index);
            }),
            ExprKind::Unary(op, x) => {
                let op = if *op == UnOp::Neg { "-" } else { "!" };
                self.node(&format!("unary {op} {span}"), |d| d.expr(x));
            }
            ExprKind::Binary(op, l, r) => self.node(&format!("binary {} {span}", op.symbol()), |d| {
                d.expr(l);
                d.expr(r);
            }),
            ExprKind::Call { callee, callee_span, type_args, args } => {
                self.node(&format!("call {callee} {} {span}", at(*callee_span)), |d| {
                    type_args.iter().for_each(|t| d.ty(t));
                    d.args(args);
                });
            }
            ExprKind::Field(base, name, name_span) => self.node(&format!("field {name} {} {span}", at(*name_span)), |d| d.expr(base)),
            ExprKind::MethodCall { receiver, method, method_span, args } => {
                self.node(&format!("method {method} {} {span}", at(*method_span)), |d| {
                    d.expr(receiver);
                    d.args(args);
                });
            }
            ExprKind::Match { scrutinee, arms } => self.node(&format!("match {span}"), |d| {
                d.expr(scrutinee);
                for arm in arms {
                    d.node("arm", |d| {
                        d.pattern(&arm.pattern);
                        d.arm_body(&arm.body);
                    });
                }
            }),
            ExprKind::StructLit { name, type_args, fields } => self.node(&format!("struct {name} {span}"), |d| {
                type_args.iter().for_each(|t| d.ty(t));
                for f in fields {
                    d.node(&format!("init {} {}", f.name, at(f.span)), |d| d.expr(&f.value));
                }
            }),
            ExprKind::TypePath(name, args) => self.node(&format!("typepath {name} {span}"), |d| args.iter().for_each(|t| d.ty(t))),
            ExprKind::If { binding, cond, then, otherwise } => self.node(&format!("if {span}"), |d| {
                if let Some(b) = binding {
                    d.binding(b);
                }
                d.expr(cond);
                d.block(then);
                match otherwise.as_deref() {
                    Some(Else::Block(b)) => d.block(b),
                    Some(Else::If(x)) => d.expr(x),
                    None => {}
                }
            }),
            ExprKind::Closure(c) => self.node(&format!("closure {span}"), |d| {
                for p in &c.params {
                    d.node(&format!("cparam {} {} {}", p.name, mode(p.mode), at(p.span)), |d| {
                        if let Some(t) = &p.ty {
                            d.ty(t);
                        }
                    });
                }
                if let Some(r) = &c.ret {
                    d.node("ret", |d| d.ty(r));
                }
                d.block(&c.body);
            }),
            ExprKind::Spawn(c) => self.node(&format!("spawn {span}"), |d| d.block(&c.body)),
            ExprKind::ChanNew { item, cap } => self.node(&format!("chan {span}"), |d| {
                d.ty(item);
                if let Some(c) = cap {
                    d.expr(c);
                }
            }),
            ExprKind::Send { chan, value } => self.node(&format!("send {span}"), |d| {
                d.expr(chan);
                d.expr(value);
            }),
            ExprKind::Recv(x) => self.node(&format!("recv {span}"), |d| d.expr(x)),
            ExprKind::Select(arms) => self.node(&format!("select {span}"), |d| {
                for arm in arms {
                    d.node(&format!("case {}", at(arm.span)), |d| {
                        match &arm.kind {
                            SelectKind::Recv { binding, chan } => d.node("receive", |d| {
                                if let Some(b) = binding {
                                    d.binding(b);
                                }
                                d.expr(chan);
                            }),
                            SelectKind::Send { chan, value } => d.node("send", |d| {
                                d.expr(chan);
                                d.expr(value);
                            }),
                            SelectKind::After(ms) => d.node("after", |d| d.expr(ms)),
                        }
                        d.arm_body(&arm.body);
                    });
                }
            }),
            ExprKind::Scope(b) => self.node(&format!("scope {span}"), |d| d.block(b)),
        }
    }

    fn args(&mut self, args: &[Arg]) {
        for a in args {
            let label = if a.mut_mark { "arg mut" } else { "arg" };
            self.node(label, |d| d.expr(&a.expr));
        }
    }

    fn pattern(&mut self, p: &Pattern) {
        let span = at(p.span);
        match &p.kind {
            PatternKind::Wildcard => self.line(&format!("pattern _ {span}")),
            PatternKind::Int(v) => self.line(&format!("pattern int {v} {span}")),
            PatternKind::Str(s) => self.line(&format!("pattern str {} {span}", quoted(s))),
            PatternKind::Bool(b) => self.line(&format!("pattern bool {b} {span}")),
            PatternKind::Variant { name, bindings: None } => self.line(&format!("pattern variant {name} {span}")),
            PatternKind::Variant { name, bindings: Some(bindings) } => {
                self.node(&format!("pattern variant {name}() {span}"), |d| bindings.iter().for_each(|b| d.binding(b)));
            }
        }
    }
}
