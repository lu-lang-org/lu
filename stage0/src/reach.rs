//! What each side of a program runs: the functions reachable from its entry
//! (`main` for the native side, `browser` for the browser) through calls,
//! functions used as values, methods, and the method tables of interface
//! values. The JavaScript backend compiles only these, and each side reports
//! what it cannot do at the user's call that leads there.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::ast::*;
use crate::checker::{Coercion, Info, Ty};
use crate::diag::Span;

pub struct Reach {
    /// Functions, and methods as `Type.method`, in the order they were reached.
    pub order: Vec<String>,
    set: HashSet<String>,
    /// For each one but the entry: the function that reached it first, and where.
    parent: HashMap<String, (String, Span)>,
    /// The ones reached only through the method tables of interface values:
    /// whether they run depends on which values are used.
    pub dynamic_only: HashSet<String>,
}

impl Reach {
    /// Where the user's code first leads to the function `key`, if it does,
    /// and what it calls there.
    pub fn call_into(&self, key: &str, std_from: usize) -> Option<(Span, String)> {
        let (caller, span) = self.parent.get(key)?;
        Some(self.user_site(caller, *span, &shown(key), std_from))
    }

    /// The user's code that leads to `span` in `key`: when that is in the
    /// standard library (or code the compiler generated), the call from the
    /// user's code into it, and the name of what it called (`http.serve`).
    pub fn user_site(&self, key: &str, span: Span, what: &str, std_from: usize) -> (Span, String) {
        let (mut key, mut span, mut what) = (key.to_string(), span, what.to_string());
        while span.start >= std_from {
            let Some((caller, site)) = self.parent.get(&key) else { break };
            what = shown(&key);
            key = caller.clone();
            span = *site;
        }
        (span, what)
    }
}

/// A function as the user writes it: `http.serve` for `http__serve`, `max`
/// for the instance `max__i`, `Agent.ask` for `Agent__s.ask`.
pub fn shown(key: &str) -> String {
    if let Some((type_name, method)) = key.split_once('.') {
        let type_name = type_name.split("__").next().unwrap_or(type_name);
        return format!("{type_name}.{method}");
    }
    let key = key.strip_suffix("__guard").unwrap_or(key);
    match key.split_once("__") {
        Some((module, rest)) if STD_MODULES.contains(&module) => {
            format!("{module}.{}", rest.split("__").next().unwrap_or(rest))
        }
        Some((name, _)) => name.to_string(),
        None => key.to_string(),
    }
}

const STD_MODULES: [&str; 8] = ["fs", "os", "io", "time", "http", "ai", "mock", "ui"];

/// `f`, or `Type.method` for a method.
pub fn fn_key(f: &FnDecl) -> String {
    match &f.receiver {
        Some(r) => match &r.ty.kind {
            TypeKind::Named(n) | TypeKind::App(n, _) => format!("{n}.{}", f.name),
            _ => f.name.clone(),
        },
        None => f.name.clone(),
    }
}

/// `opaque` functions are reached, but what they call is not followed.
pub fn reach(program: &Program, info: &Info, entry: &str, opaque: &[&str]) -> Reach {
    let full = walk(program, info, entry, opaque, true);
    let fixed = walk(program, info, entry, opaque, false);
    let dynamic_only = full.order.iter().filter(|k| !fixed.set.contains(*k)).cloned().collect();
    Reach { dynamic_only, ..full }
}

/// The functions reachable from `entry`, through method tables too when `dynamic`.
fn walk(program: &Program, info: &Info, entry: &str, opaque: &[&str], dynamic: bool) -> Reach {
    let bodies: HashMap<String, &FnDecl> = program
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Fn(f) => Some((fn_key(f), f)),
            _ => None,
        })
        .collect();
    let mut r = Reach { order: Vec::new(), set: HashSet::new(), parent: HashMap::new(), dynamic_only: HashSet::new() };
    let mut queue = VecDeque::new();
    if bodies.contains_key(entry) {
        r.set.insert(entry.to_string());
        r.order.push(entry.to_string());
        queue.push_back(entry.to_string());
    }
    while let Some(key) = queue.pop_front() {
        if opaque.contains(&key.as_str()) {
            continue;
        }
        let f = bodies[&key];
        let mut refs = Vec::new();
        visit_block(&f.body, &mut |e| refs.extend(references(info, e, dynamic)));
        for (callee, span) in refs {
            if bodies.contains_key(&callee) && r.set.insert(callee.clone()) {
                r.order.push(callee.clone());
                r.parent.insert(callee.clone(), (key.clone(), span));
                queue.push_back(callee);
            }
        }
    }
    r
}

/// The functions and methods one expression refers to (not those inside it).
fn references(info: &Info, e: &Expr, dynamic: bool) -> Vec<(String, Span)> {
    let mut out = Vec::new();
    match &e.kind {
        ExprKind::Ident(name) if info.fn_refs.contains(&e.id) => out.push((name.clone(), e.span)),
        ExprKind::Call { callee, .. } if !info.fn_calls.contains_key(&e.id) && info.fns.contains_key(callee) => {
            out.push((callee.clone(), e.span));
        }
        ExprKind::MethodCall { receiver, method, .. } => {
            if let Some(name) = info.lu_module_calls.get(&e.id) {
                out.push((name.clone(), e.span));
            } else if let Some(type_name) = info.ty(receiver).type_name() {
                if info.methods.contains_key(&(type_name.to_string(), method.clone())) {
                    out.push((format!("{type_name}.{method}"), e.span));
                }
            }
        }
        // A typed error passed on as an `Error` gives its `message()`.
        ExprKind::Propagate(inner) => {
            if let Ty::Result(_, err) = info.final_ty(inner) {
                if let Some(t) = err.type_name() {
                    out.push((format!("{t}.message"), e.span));
                }
            }
        }
        _ => {}
    }
    // A value used as an interface value: the methods of its method table.
    if let Some(iface) = info.coercions.get(&e.id).and_then(Coercion::iface).filter(|_| dynamic) {
        if let (Ty::Iface(name, _), Some(t)) = (iface, info.ty(e).type_name()) {
            if let Some(i) = info.interfaces.get(name) {
                for (method, _) in &i.methods {
                    out.push((format!("{t}.{method}"), e.span));
                }
            }
        }
    }
    out
}

/// Calls `f` on every expression of a block, nested ones (and closure
/// bodies) included, outer ones first.
pub fn visit_block(b: &Block, f: &mut dyn FnMut(&Expr)) {
    for s in &b.stmts {
        visit_stmt(s, f);
    }
}

fn visit_stmt(s: &Stmt, f: &mut dyn FnMut(&Expr)) {
    match s {
        Stmt::Let { value, .. } => visit_expr(value, f),
        Stmt::Assign { target, value, .. } => {
            visit_expr(target, f);
            visit_expr(value, f);
        }
        Stmt::Expr(e) | Stmt::Return(Some(e), _) => visit_expr(e, f),
        Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => {}
        Stmt::For(fs) => {
            match &fs.kind {
                ForKind::Infinite => {}
                ForKind::Cond(c) => visit_expr(c, f),
                ForKind::Range { start, end, .. } => {
                    visit_expr(start, f);
                    visit_expr(end, f);
                }
                ForKind::Each { iter, .. } => visit_expr(iter, f),
            }
            visit_block(&fs.body, f);
        }
    }
}

fn visit_arm(body: &ArmBody, f: &mut dyn FnMut(&Expr)) {
    match body {
        ArmBody::Expr(e) => visit_expr(e, f),
        ArmBody::Block(b) => visit_block(b, f),
    }
}

pub fn visit_expr(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    f(e);
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::None | ExprKind::TypePath(..) | ExprKind::Ident(_) => {}
        ExprKind::Str(segments) => {
            for s in segments {
                if let StrSegment::Expr(x) = s {
                    visit_expr(x, f);
                }
            }
        }
        ExprKind::List(items) => items.iter().for_each(|x| visit_expr(x, f)),
        ExprKind::Map(entries) => entries.iter().for_each(|(k, v)| {
            visit_expr(k, f);
            visit_expr(v, f);
        }),
        ExprKind::Propagate(x) | ExprKind::Unary(_, x) | ExprKind::Recv(x) | ExprKind::Field(x, ..) => visit_expr(x, f),
        ExprKind::Or { value, handler, .. } => {
            visit_expr(value, f);
            match handler {
                OrHandler::Value(x) => visit_expr(x, f),
                OrHandler::Block(b) => visit_block(b, f),
            }
        }
        ExprKind::TryCatch { body, handler, .. } => {
            visit_block(body, f);
            visit_block(handler, f);
        }
        ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) => {
            visit_expr(a, f);
            visit_expr(b, f);
        }
        ExprKind::Send { chan, value } => {
            visit_expr(chan, f);
            visit_expr(value, f);
        }
        ExprKind::Call { args, .. } => args.iter().for_each(|a| visit_expr(&a.expr, f)),
        ExprKind::MethodCall { receiver, args, .. } => {
            visit_expr(receiver, f);
            args.iter().for_each(|a| visit_expr(&a.expr, f));
        }
        ExprKind::Match { scrutinee, arms } => {
            visit_expr(scrutinee, f);
            arms.iter().for_each(|a| visit_arm(&a.body, f));
        }
        ExprKind::StructLit { fields, .. } => fields.iter().for_each(|fi| visit_expr(&fi.value, f)),
        ExprKind::If { cond, then, otherwise, .. } => {
            visit_expr(cond, f);
            visit_block(then, f);
            match otherwise.as_deref() {
                Some(Else::Block(b)) => visit_block(b, f),
                Some(Else::If(x)) => visit_expr(x, f),
                None => {}
            }
        }
        ExprKind::Closure(c) | ExprKind::Spawn(c) => visit_block(&c.body, f),
        ExprKind::ChanNew { cap, .. } => {
            if let Some(c) = cap {
                visit_expr(c, f);
            }
        }
        ExprKind::Select(arms) => {
            for arm in arms {
                match &arm.kind {
                    SelectKind::Recv { chan, .. } => visit_expr(chan, f),
                    SelectKind::Send { chan, value } => {
                        visit_expr(chan, f);
                        visit_expr(value, f);
                    }
                    SelectKind::After(ms) => visit_expr(ms, f),
                }
                visit_arm(&arm.body, f);
            }
        }
        ExprKind::Scope(b) => visit_block(b, f),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_std_names() {
        assert_eq!(shown("http__serve"), "http.serve");
        assert_eq!(shown("WebSocket.send"), "WebSocket.send");
        assert_eq!(shown("http__json__T5Reply"), "http.json");
        assert_eq!(shown("Agent__s.ask"), "Agent.ask");
        assert_eq!(shown("max__i"), "max");
        assert_eq!(shown("main__guard"), "main");
    }
}
