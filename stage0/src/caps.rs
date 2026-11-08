//! Capabilities at compile time (SPEC §10): a function with a `uses` clause,
//! or given to `ai.tool`, may only reach the standard library operations its
//! capabilities allow. Calls are followed through functions and methods at
//! any depth; calls through interfaces and function values cannot be, and
//! the runtime covers those.

use std::collections::HashMap;

use crate::ast::*;
use crate::checker::Info;
use crate::diag::{Diag, Span};
use crate::tools::Limited;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Effect {
    Net,
    FsRead,
    FsWrite,
    Env,
    Exit,
    Process,
}

impl Effect {
    fn of(module: &str, name: &str) -> Option<Effect> {
        Some(match (module, name) {
            ("fs", "read_file" | "exists" | "list_dir") => Effect::FsRead,
            ("fs", "write_file") => Effect::FsWrite,
            ("http", _) | ("sys", "listen" | "connect") => Effect::Net,
            ("os", "env") => Effect::Env,
            ("os", "exit") => Effect::Exit,
            ("os", "run") => Effect::Process,
            _ => return None,
        })
    }

    fn doing(self) -> &'static str {
        match self {
            Effect::Net => "use the network",
            Effect::FsRead => "read files",
            Effect::FsWrite => "write files",
            Effect::Env => "read the environment",
            Effect::Exit => "end the program",
            Effect::Process => "run programs",
        }
    }

    fn capability(self) -> &'static str {
        match self {
            Effect::Net => "net(\"host\")",
            Effect::FsRead => "fs.read(\"dir\")",
            Effect::FsWrite => "fs.write(\"dir\")",
            Effect::Env => "env(\"NAME\")",
            Effect::Exit => "exit",
            Effect::Process => "process(\"name\")",
        }
    }

    fn allowed_by(self, cap: &Capability) -> bool {
        match (self, cap.kind.as_str()) {
            (Effect::Net, "net") | (Effect::FsWrite, "fs.write") | (Effect::Env, "env") | (Effect::Exit, "exit") | (Effect::Process, "process") => true,
            (Effect::FsRead, "fs.read" | "fs.write") => true,
            _ => false,
        }
    }
}

/// Where an effect happens: the operation and its span.
#[derive(Clone)]
struct Site {
    what: String,
    span: Span,
}

pub fn check(program: &Program, info: &Info, limited: &[Limited]) -> Result<(), Vec<Diag>> {
    // Each function's own effects and the functions it calls.
    let mut direct: HashMap<String, HashMap<Effect, Site>> = HashMap::new();
    let mut calls: HashMap<String, Vec<(String, Site)>> = HashMap::new();
    for item in &program.items {
        let Item::Fn(f) = item else { continue };
        let key = fn_key(f);
        let mut walker = Walker { info, effects: HashMap::new(), calls: Vec::new() };
        walker.block(&f.body);
        direct.insert(key.clone(), walker.effects);
        calls.insert(key, walker.calls);
    }
    // Everything reachable, to a fixed point.
    let mut reach = direct.clone();
    loop {
        let mut changed = false;
        for (f, callees) in &calls {
            for (callee, call_site) in callees {
                let Some(theirs) = reach.get(callee).cloned() else { continue };
                let mine = reach.get_mut(f).unwrap();
                // Shown where this function makes the call that leads to it.
                for effect in theirs.into_keys() {
                    if !mine.contains_key(&effect) {
                        mine.insert(effect, call_site.clone());
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    let mut diags = Vec::new();
    for l in limited {
        let Some(effects) = reach.get(&l.name) else { continue };
        let mut effects: Vec<(&Effect, &Site)> = effects.iter().collect();
        effects.sort_by_key(|(e, _)| **e);
        for (effect, site) in effects {
            if l.caps.iter().any(|c| effect.allowed_by(c)) {
                continue;
            }
            let message = if l.caps.is_empty() {
                format!("`{}` is a tool without a `uses` clause, so it cannot {}", l.name, effect.doing())
            } else {
                format!("`{}` may {}, but its `uses` clause does not allow it", l.name, effect.doing())
            };
            diags.push(
                Diag::new(message, l.span)
                    .with_note(site.span, format!("`{}` is called here", site.what))
                    .with_help(format!("add `uses {}`", effect.capability())),
            );
        }
    }
    if diags.is_empty() { Ok(()) } else { Err(diags) }
}

/// `f`, or `Type.method` for a method.
fn fn_key(f: &FnDecl) -> String {
    match &f.receiver {
        Some(r) => match &r.ty.kind {
            TypeKind::Named(n) | TypeKind::App(n, _) => format!("{n}.{}", f.name),
            _ => f.name.clone(),
        },
        None => f.name.clone(),
    }
}

struct Walker<'a> {
    info: &'a Info,
    effects: HashMap<Effect, Site>,
    calls: Vec<(String, Site)>,
}

impl Walker<'_> {
    /// A call (or a use as a value) of `key`. The adapters `ai.tool` makes
    /// are not followed: building a tool does not run it, and a tool is
    /// checked on its own.
    fn call(&mut self, key: &str, shown: String, span: Span) {
        if key.ends_with("__tool") || key.ends_with("__run") {
            return;
        }
        self.calls.push((key.to_string(), Site { what: shown, span }));
    }

    fn block(&mut self, b: &Block) {
        for s in &b.stmts {
            match s {
                Stmt::Let { value, .. } => self.expr(value),
                Stmt::Assign { target, value, .. } => {
                    self.expr(target);
                    self.expr(value);
                }
                Stmt::Expr(e) | Stmt::Return(Some(e), _) => self.expr(e),
                Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => {}
                Stmt::For(f) => {
                    match &f.kind {
                        ForKind::Infinite => {}
                        ForKind::Cond(c) => self.expr(c),
                        ForKind::Range { start, end, .. } => {
                            self.expr(start);
                            self.expr(end);
                        }
                        ForKind::Each { iter, .. } => self.expr(iter),
                    }
                    self.block(&f.body);
                }
            }
        }
    }

    fn arm(&mut self, body: &ArmBody) {
        match body {
            ArmBody::Expr(e) => self.expr(e),
            ArmBody::Block(b) => self.block(b),
        }
    }

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::None | ExprKind::TypePath(..) => {}
            // A function used as a value may be called: it counts.
            ExprKind::Ident(name) => {
                if self.info.fn_refs.contains(&e.id) {
                    self.call(name, shown(name), e.span);
                }
            }
            ExprKind::Str(segments) => {
                for s in segments {
                    if let StrSegment::Expr(x) = s {
                        self.expr(x);
                    }
                }
            }
            ExprKind::List(items) => items.iter().for_each(|x| self.expr(x)),
            ExprKind::Map(entries) => entries.iter().for_each(|(k, v)| {
                self.expr(k);
                self.expr(v);
            }),
            ExprKind::Propagate(x) | ExprKind::Unary(_, x) | ExprKind::Recv(x) | ExprKind::Field(x, ..) => self.expr(x),
            ExprKind::Or { value, handler, .. } => {
                self.expr(value);
                match handler {
                    OrHandler::Value(x) => self.expr(x),
                    OrHandler::Block(b) => self.block(b),
                }
            }
            ExprKind::TryCatch { body, handler, .. } => {
                self.block(body);
                self.block(handler);
            }
            ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) => {
                self.expr(a);
                self.expr(b);
            }
            ExprKind::Send { chan, value } => {
                self.expr(chan);
                self.expr(value);
            }
            ExprKind::Call { callee, args, .. } => {
                if !self.info.fn_calls.contains_key(&e.id) && self.info.fns.contains_key(callee) {
                    self.call(callee, shown(callee), e.span);
                }
                args.iter().for_each(|a| self.expr(&a.expr));
            }
            ExprKind::MethodCall { receiver, method, args, .. } => {
                if let Some(name) = self.info.lu_module_calls.get(&e.id) {
                    let module = match &receiver.kind {
                        ExprKind::Ident(m) => m.clone(),
                        _ => String::new(),
                    };
                    self.call(name, format!("{module}.{method}"), e.span);
                } else if self.info.module_calls.contains(&e.id) {
                    if let ExprKind::Ident(module) = &receiver.kind {
                        if let Some(effect) = Effect::of(module, method) {
                            self.effects.entry(effect).or_insert(Site { what: format!("{module}.{method}"), span: e.span });
                        }
                    }
                } else if let Some(type_name) = self.info.ty(receiver).type_name() {
                    if self.info.methods.contains_key(&(type_name.to_string(), method.clone())) {
                        self.call(&format!("{type_name}.{method}"), format!("{type_name}.{method}"), e.span);
                    }
                }
                self.expr(receiver);
                args.iter().for_each(|a| self.expr(&a.expr));
            }
            ExprKind::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                arms.iter().for_each(|a| self.arm(&a.body));
            }
            ExprKind::StructLit { fields, .. } => fields.iter().for_each(|f| self.expr(&f.value)),
            ExprKind::If { cond, then, otherwise, .. } => {
                self.expr(cond);
                self.block(then);
                match otherwise.as_deref() {
                    Some(Else::Block(b)) => self.block(b),
                    Some(Else::If(x)) => self.expr(x),
                    None => {}
                }
            }
            ExprKind::Closure(c) | ExprKind::Spawn(c) => self.block(&c.body),
            ExprKind::ChanNew { cap, .. } => {
                if let Some(c) = cap {
                    self.expr(c);
                }
            }
            ExprKind::Select(arms) => {
                for arm in arms {
                    match &arm.kind {
                        SelectKind::Recv { chan, .. } => self.expr(chan),
                        SelectKind::Send { chan, value } => {
                            self.expr(chan);
                            self.expr(value);
                        }
                        SelectKind::After(ms) => self.expr(ms),
                    }
                    self.arm(&arm.body);
                }
            }
            ExprKind::Scope(b) => self.block(b),
        }
    }
}

/// A function's name as written: without the `__guard` the compiler adds.
fn shown(name: &str) -> String {
    name.strip_suffix("__guard").unwrap_or(name).to_string()
}
