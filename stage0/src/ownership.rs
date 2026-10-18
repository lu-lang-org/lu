//! Ownership checker (SPEC §6): every value has one owner. Using a value in
//! a move position (a `let`, an assignment, an `own` argument, a `return`,
//! a literal...) moves it, and the source cannot be used again until it is
//! assigned a new value. A field of a variable the function owns can be
//! moved on its own (the rest of the variable stays usable). Borrows (read
//! and `mut` parameters, loop variables, match bindings of a place, captured
//! variables) cannot be moved out of, and neither can list items: those are
//! cloned.
//!
//! The analysis is per function and flow-sensitive: the set of moved
//! variables is joined after branches, and loop bodies are analysed with
//! what the previous iteration moved. It runs on the generic program, where
//! a type parameter is a copy type only if its bounds make it one.

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::checker::{FnSig, Handle, Info, Ty};
use crate::diag::{Diag, Span};

pub fn check(program: &Program, info: &Info) -> Result<(), Vec<Diag>> {
    let mut owner = Owner {
        info,
        diags: Vec::new(),
        reported: HashSet::new(),
        scopes: Vec::new(),
        bindings: HashMap::new(),
        state: Some(HashMap::new()),
        quiet: 0,
        loops: Vec::new(),
        tries: Vec::new(),
        barrier: 0,
        copy_params: HashSet::new(),
        iterating: Vec::new(),
        synthetic: usize::MAX / 2,
        scope_borrows: Vec::new(),
    };
    for item in &program.items {
        if let Item::Fn(f) = item {
            owner.function(f);
        }
    }
    if owner.diags.is_empty() {
        Ok(())
    } else {
        owner.diags.sort_by_key(|d| d.span.start);
        Err(owner.diags)
    }
}

/// What may have been moved, with where: a variable (by declaration offset)
/// and the path of fields moved out of it (empty for the whole variable).
/// `None` where the code is unreachable.
type State = Option<HashMap<(usize, Vec<String>), Span>>;

/// Two paths overlap when one is a prefix of the other (`a` and `a.b`). A
/// marker (`#part`, `#replaced`) stands for an unknown part, so it overlaps
/// any field.
fn overlaps(a: &[String], b: &[String]) -> bool {
    a.iter().zip(b).all(|(x, y)| x == y || x.starts_with('#') || y.starts_with('#'))
}

/// The path element marking that a match binding was moved out of a value.
const PART: &str = "#part";
/// The path marking a match binding whose value an assignment replaced.
const REPLACED: &str = "#replaced";

/// `p.body.left` for display.
fn show(root: &str, path: &[String]) -> String {
    let mut text = root.to_string();
    for part in path.iter().filter(|p| *p != PART && *p != REPLACED) {
        if part == "[]" {
            text.push_str("[...]");
        } else {
            text.push('.');
            text.push_str(part);
        }
    }
    text
}

/// Both paths may have been taken: moved on either means maybe moved.
fn join(a: State, b: State) -> State {
    match (a, b) {
        (None, other) | (other, None) => other,
        (Some(mut a), Some(b)) => {
            for (k, v) in b {
                a.entry(k).or_insert(v);
            }
            Some(a)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Borrow {
    Param,
    MutParam,
    LoopVar,
    MatchBinding,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Access {
    Owned,
    Borrowed(Borrow),
}

struct Binding {
    ty: Ty,
    access: Access,
    /// The scope that declares it (below `barrier`: captured by a closure).
    scope: usize,
    /// For a binding of a value the function owns (`match t { Node(l) => ... }`):
    /// that value, which moving the binding moves.
    parent: Option<(usize, Vec<String>)>,
}

/// Who owns the bindings of `match` or `if let`.
enum Scrutinee {
    /// A temporary: the bindings own its parts.
    Temporary,
    /// A place the function owns: moving a binding moves the place.
    Owned(usize, Vec<String>),
    /// A borrowed place: the bindings borrow it.
    Borrowed,
}

#[derive(Default)]
struct LoopFrame {
    breaks: State,
    continues: State,
}

struct Owner<'a> {
    info: &'a Info,
    diags: Vec<Diag>,
    /// (use offset, variable) pairs already reported.
    reported: HashSet<(usize, usize)>,
    scopes: Vec<HashMap<String, usize>>,
    bindings: HashMap<usize, Binding>,
    state: State,
    /// Above zero while computing a loop's first iteration: no errors.
    quiet: usize,
    loops: Vec<LoopFrame>,
    /// For each enclosing `try`: the states at its `?`s, where `catch` starts.
    tries: Vec<State>,
    /// Scopes below this index belong to the functions around a closure.
    barrier: usize,
    /// Type parameters whose bounds make them copy types (`Eq`, `Ordered`, `Hash`).
    copy_params: HashSet<String>,
    /// The places that enclosing `for x in place` loops iterate over.
    iterating: Vec<(usize, Vec<String>)>,
    /// Keys for the variables a task owns, beyond any source offset.
    synthetic: usize,
    /// For each enclosing `scope`: the variables its tasks borrow.
    scope_borrows: Vec<HashSet<usize>>,
}

impl<'a> Owner<'a> {
    fn error(&mut self, key: (usize, usize), diag: Diag) {
        if self.quiet == 0 && self.reported.insert(key) {
            self.diags.push(diag);
        }
    }

    /// Copy types are duplicated instead of moved: `int`, `bool`, `str` and
    /// `Error` (immutable), function values, plain enums, copy structs, and
    /// optionals and results of those.
    fn is_copy(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Param(p) => self.copy_params.contains(p),
            Ty::Optional(t) => self.is_copy(t),
            Ty::Result(t, e) => self.is_copy(t) && self.is_copy(e),
            Ty::Struct(_, args) => self.info.is_copy(ty) && args.iter().all(|a| self.is_copy(a)),
            other => self.info.is_copy(other),
        }
    }

    // ------------------------------------------------------------ bindings

    fn declare(&mut self, name: &str, key: usize, ty: Ty, access: Access) {
        let scope = self.scopes.len() - 1;
        self.scopes.last_mut().unwrap().insert(name.to_string(), key);
        self.bindings.insert(key, Binding { ty, access, scope, parent: None });
        self.reinit(key, &[]);
    }

    /// The match bindings that are parts of `key` at `path` belong to its old
    /// value, which an assignment replaces: they cannot be used any more.
    fn detach_bindings(&mut self, key: usize, path: &[String], span: Span) {
        let visible: Vec<usize> = self.scopes.iter().flat_map(|s| s.values().copied()).collect();
        for b in visible {
            if self.bindings[&b].parent.as_ref().is_some_and(|(k, p)| *k == key && overlaps(p, path)) {
                if let Some(state) = &mut self.state {
                    state.entry((b, vec![REPLACED.to_string()])).or_insert(span);
                }
            }
        }
    }

    /// `key` at `path` holds a value again: forget the moves inside it.
    fn reinit(&mut self, key: usize, path: &[String]) {
        if let Some(state) = &mut self.state {
            state.retain(|(k, moved), _| *k != key || !moved.starts_with(path));
        }
    }

    fn lookup(&self, name: &str) -> Option<usize> {
        self.scopes.iter().rev().find_map(|s| s.get(name).copied())
    }

    fn local_ty(&self, span: Span) -> Ty {
        self.info.local_types.get(&span.start).cloned().unwrap_or(Ty::Error)
    }

    /// The first move recorded for `key` at a path accepted by `hit`.
    fn find_move(&self, key: usize, hit: impl Fn(&[String]) -> bool) -> Option<(Vec<String>, Span)> {
        let state = self.state.as_ref()?;
        let mut moved: Vec<(&Vec<String>, Span)> =
            state.iter().filter(|((k, p), _)| *k == key && hit(p)).map(|((_, p), s)| (p, *s)).collect();
        moved.sort_by_key(|(_, s)| s.start);
        moved.first().map(|(p, s)| ((*p).clone(), *s))
    }

    /// A use of `name` (the variable `key`) at `path`: nothing overlapping it
    /// may have been moved, nor the value a match binding is part of.
    fn check_not_moved(&mut self, key: usize, name: &str, path: &[String], span: Span) {
        if self.bindings[&key].scope < self.barrier {
            return; // reported where the closure is created
        }
        if let Some((moved_path, moved_at)) = self.find_move(key, |p| overlaps(p, path)) {
            self.report_moved(key, &show(name, &moved_path), moved_path.last().map(String::as_str), moved_at, span);
            return;
        }
        // A binding of `match t { Node(l) => ... }` is part of `t`.
        if let Some((parent, parent_path)) = self.bindings[&key].parent.clone() {
            if let Some((_, moved_at)) = self.find_move(parent, |p| parent_path.starts_with(p)) {
                let diag = Diag::new(format!("use of `{name}` after the value it is part of was moved"), span)
                    .with_note(moved_at, "the value was moved here")
                    .with_help(format!("clone `{name}` before that, if both are needed"));
                self.error((span.start, key), diag);
            }
        }
    }

    /// `marker` is the last element of the moved path, which tells how it moved.
    fn report_moved(&mut self, key: usize, what: &str, marker: Option<&str>, moved_at: Span, span: Span) {
        // A move after the use in the source happened in an earlier iteration.
        let earlier = if moved_at.start >= span.start { ", in an earlier iteration of the loop" } else { "" };
        let (message, note, help) = match marker {
            Some(PART) => (
                format!("use of `{what}` after a part of it was moved"),
                format!("a part of `{what}` moved here{earlier}"),
                "a match binding moved that part; clone the binding instead, if both are needed".to_string(),
            ),
            Some(REPLACED) => (
                format!("use of `{what}` after the value it is part of was replaced"),
                format!("replaced here{earlier}"),
                format!("use `{what}` before the assignment, or clone it"),
            ),
            _ if matches!(self.bindings[&key].ty, Ty::Handle(Handle::Task, _)) => (
                format!("use of moved value `{what}`"),
                format!("`{what}` moved here{earlier}"),
                "a task is waited for once: keep the result of `wait()` instead".to_string(),
            ),
            _ => (
                format!("use of moved value `{what}`"),
                format!("`{what}` moved here{earlier}"),
                format!("use `{what}.clone()` where it is moved, if both places need it"),
            ),
        };
        self.error((span.start, key), Diag::new(message, span).with_note(moved_at, note).with_help(help));
    }

    // ----------------------------------------------------------- functions

    fn function(&mut self, f: &FnDecl) {
        let sig: &FnSig = match &f.receiver {
            None => &self.info.fns[&f.name],
            Some(receiver) => {
                let type_name = match &receiver.ty.kind {
                    TypeKind::Named(n) | TypeKind::App(n, _) => n.clone(),
                    _ => return,
                };
                match self.info.methods.get(&(type_name, f.name.clone())) {
                    Some(m) => &m.sig,
                    None => return,
                }
            }
        };
        self.copy_params = sig
            .type_params
            .iter()
            .filter(|(_, bounds)| bounds.iter().any(|b| matches!(b, Ty::Iface(n, _) if matches!(n.as_str(), "Eq" | "Ordered" | "Hash"))))
            .map(|(n, _)| n.clone())
            .collect();
        self.state = Some(HashMap::new());
        self.scopes = vec![HashMap::new()];
        self.barrier = 0;
        if let Some(receiver) = &f.receiver {
            let ty = self.info.receiver_types.get(&receiver.span.start).cloned().unwrap_or(Ty::Error);
            self.declare(&receiver.name, receiver.span.start, ty, param_access(receiver.mode));
        }
        for (p, (_, mode, ty)) in f.params.iter().zip(&sig.params) {
            self.declare(&p.name, p.span.start, ty.clone(), param_access(*mode));
        }
        self.block(&f.body);
    }

    // ---------------------------------------------------------- statements

    fn block(&mut self, block: &Block) {
        self.value_block(block, false);
    }

    /// A block whose last expression is its value, moved out with `consume`.
    fn value_block(&mut self, block: &Block, consume: bool) {
        self.scopes.push(HashMap::new());
        for (i, stmt) in block.stmts.iter().enumerate() {
            match stmt {
                Stmt::Expr(e) if consume && i + 1 == block.stmts.len() => self.expr(e, true),
                _ => self.stmt(stmt),
            }
        }
        self.scopes.pop();
    }

    fn stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Let { name, name_span, value, .. } => {
                self.expr(value, true);
                if name != "_" {
                    let ty = self.local_ty(*name_span);
                    self.declare(name, name_span.start, ty, Access::Owned);
                }
            }
            Stmt::Assign { target, op, value } => {
                self.expr(value, true);
                match (&target.kind, op) {
                    // A new value: the variable (or field) can be used again.
                    (_, AssignOp::Set) if self.field_path(target).is_some() => {
                        let (root, path) = self.field_path(target).unwrap();
                        if let Some(key) = self.lookup(&root) {
                            // Writing a field of a value moved as a whole is a use.
                            if let Some((_, parent)) = path.split_last() {
                                if let Some((moved_path, moved_at)) = self.find_move(key, |p| parent.starts_with(p)) {
                                    let what = show(&root, &moved_path);
                                    self.report_moved(key, &what, None, moved_at, target.span);
                                }
                            }
                            self.reinit(key, &path);
                            self.detach_bindings(key, &path, target.span);
                        }
                    }
                    _ => self.expr(target, false),
                }
            }
            Stmt::Expr(e) => self.expr(e, false),
            Stmt::Return(value, _) => {
                if let Some(v) = value {
                    self.expr(v, true);
                }
                self.state = None;
            }
            Stmt::Break(_) => {
                let state = self.state.take();
                if let Some(frame) = self.loops.last_mut() {
                    frame.breaks = join(frame.breaks.take(), state);
                }
            }
            Stmt::Continue(_) => {
                let state = self.state.take();
                if let Some(frame) = self.loops.last_mut() {
                    frame.continues = join(frame.continues.take(), state);
                }
            }
            Stmt::For(f) => self.for_loop(f),
        }
    }

    fn for_loop(&mut self, f: &ForStmt) {
        self.scopes.push(HashMap::new());
        let mut iterated = false;
        // The header runs once, before the first iteration (a condition runs
        // before each one, so it belongs to the body).
        match &f.kind {
            ForKind::Infinite | ForKind::Cond(_) => {}
            ForKind::Range { var, var_span, start, end } => {
                self.expr(start, false);
                self.expr(end, false);
                if var != "_" {
                    self.declare(var, var_span.start, Ty::Int, Access::Owned);
                }
            }
            ForKind::Each { var, var_span, owned, iter } => {
                self.expr(iter, *owned);
                // Values received from a channel belong to the loop.
                let received = matches!(self.info.ty(iter), Ty::Handle(Handle::Chan, _));
                if !owned && !received {
                    if let Some(key) = self.field_path(iter).and_then(|(root, path)| Some((self.lookup(&root)?, path))) {
                        self.iterating.push(key);
                        iterated = true;
                    }
                }
                if var != "_" {
                    let ty = self.local_ty(*var_span);
                    let access = if *owned || received { Access::Owned } else { Access::Borrowed(Borrow::LoopVar) };
                    self.declare(var, var_span.start, ty, access);
                }
            }
        }
        // The first pass finds what an iteration moves; the second checks the
        // body with that moved at its start, as in any later iteration.
        let entry = self.state.clone();
        self.quiet += 1;
        let (end, _) = self.loop_pass(f);
        self.quiet -= 1;
        self.state = join(entry, end);
        let head = self.state.clone();
        let (_, breaks) = self.loop_pass(f);
        self.state = match f.kind {
            ForKind::Infinite => breaks,
            _ => join(breaks, head),
        };
        if iterated {
            self.iterating.pop();
        }
        self.scopes.pop();
    }

    /// One iteration from the current state: the state at its end (with the
    /// `continue`s) and the states at its `break`s.
    fn loop_pass(&mut self, f: &ForStmt) -> (State, State) {
        let start = self.state.clone();
        self.loops.push(LoopFrame::default());
        match &f.kind {
            ForKind::Cond(cond) => self.expr(cond, false),
            // Each iteration has a new loop variable.
            ForKind::Range { var_span, .. } | ForKind::Each { var_span, .. } => self.reinit(var_span.start, &[]),
            ForKind::Infinite => {}
        }
        let after_cond = self.state.clone();
        self.block(&f.body);
        let frame = self.loops.pop().unwrap();
        let end = join(self.state.take(), frame.continues);
        self.state = start;
        let breaks = match f.kind {
            // Leaving because the condition is false.
            ForKind::Cond(_) => join(frame.breaks, after_cond),
            _ => frame.breaks,
        };
        (end, breaks)
    }

    // --------------------------------------------------------- expressions

    /// Visits an expression; with `consume`, its value is moved.
    fn expr(&mut self, e: &Expr, consume: bool) {
        match &e.kind {
            ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::None | ExprKind::TypePath(..) => {}
            ExprKind::Str(segments) => {
                for s in segments {
                    if let StrSegment::Expr(x) = s {
                        self.expr(x, false);
                    }
                }
            }
            ExprKind::Ident(_) | ExprKind::Field(..) | ExprKind::Index(..) => {
                if self.info.variant_refs.contains_key(&e.id) || self.info.fn_refs.contains(&e.id) {
                    return;
                }
                self.place(e, consume);
            }
            ExprKind::Unary(_, x) => self.expr(x, false),
            ExprKind::Binary(BinOp::Coalesce, l, r) => {
                self.expr(l, true);
                let before = self.state.clone();
                self.expr(r, consume);
                self.state = join(before, self.state.take());
            }
            ExprKind::Binary(BinOp::And | BinOp::Or, l, r) => {
                self.expr(l, false);
                let before = self.state.clone();
                self.expr(r, false);
                self.state = join(before, self.state.take());
            }
            ExprKind::Binary(_, l, r) => {
                self.expr(l, false);
                self.expr(r, false);
            }
            ExprKind::List(items) => {
                for item in items {
                    self.expr(item, true);
                }
            }
            ExprKind::Map(entries) => {
                for (k, v) in entries {
                    self.expr(k, true);
                    self.expr(v, true);
                }
            }
            ExprKind::StructLit { fields, .. } => {
                for f in fields {
                    self.expr(&f.value, true);
                }
            }
            ExprKind::Propagate(x) => {
                self.expr(x, true);
                // On failure, the error goes to the enclosing `catch`.
                if let Some(frame) = self.tries.last_mut() {
                    *frame = join(frame.take(), self.state.clone());
                }
            }
            ExprKind::Or { value, binding, handler } => {
                self.expr(value, true);
                let before = self.state.clone();
                match handler {
                    OrHandler::Value(fallback) => self.expr(fallback, consume),
                    OrHandler::Block(block) => {
                        self.scopes.push(HashMap::new());
                        if let Some((name, span)) = binding {
                            if name != "_" {
                                let ty = self.local_ty(*span);
                                self.declare(name, span.start, ty, Access::Owned);
                            }
                        }
                        self.value_block(block, consume);
                        self.scopes.pop();
                    }
                }
                self.state = join(before, self.state.take());
            }
            ExprKind::TryCatch { body, binding, handler } => {
                self.tries.push(None);
                self.value_block(body, consume);
                let body_end = self.state.take();
                self.state = self.tries.pop().unwrap();
                self.scopes.push(HashMap::new());
                let (name, span) = binding;
                if name != "_" {
                    let ty = self.local_ty(*span);
                    self.declare(name, span.start, ty, Access::Owned);
                }
                self.value_block(handler, consume);
                self.scopes.pop();
                self.state = join(body_end, self.state.take());
            }
            ExprKind::Call { callee, callee_span, args, .. } => {
                if self.info.fn_calls.contains_key(&e.id) {
                    if let Some(key) = self.lookup(callee) {
                        self.check_not_moved(key, callee, &[], *callee_span);
                    }
                }
                self.args(args);
                if callee == "panic" && !self.info.fn_calls.contains_key(&e.id) {
                    self.state = None;
                }
            }
            ExprKind::MethodCall { receiver, method, args, .. } => {
                let is_module = self.info.module_calls.contains(&e.id);
                if !is_module && !self.info.variant_refs.contains_key(&e.id) {
                    let mode = self.info.arg_modes.get(&receiver.id).copied().unwrap_or(Mode::Read);
                    self.expr(receiver, mode == Mode::Own);
                }
                self.args(args);
                if is_module && method == "exit" && matches!(&receiver.kind, ExprKind::Ident(m) if m == "os") {
                    self.state = None;
                }
            }
            ExprKind::If { binding, cond, then, otherwise } => {
                let scrutinee = if binding.is_some() { self.scrutinee(cond) } else { Scrutinee::Temporary };
                self.expr(cond, binding.is_some() && matches!(scrutinee, Scrutinee::Temporary));
                let after_cond = self.state.clone();
                self.scopes.push(HashMap::new());
                if let Some((name, span)) = binding {
                    self.declare_binding(name, *span, &scrutinee);
                }
                self.value_block(then, consume);
                self.scopes.pop();
                let then_end = self.state.take();
                self.state = after_cond;
                match otherwise.as_deref() {
                    Some(Else::Block(b)) => self.value_block(b, consume),
                    Some(Else::If(x)) => self.expr(x, consume),
                    None => {}
                }
                self.state = join(then_end, self.state.take());
            }
            ExprKind::Match { scrutinee, arms } => {
                let owner = self.scrutinee(scrutinee);
                self.expr(scrutinee, matches!(owner, Scrutinee::Temporary));
                let start = self.state.clone();
                let mut end: State = None;
                for arm in arms {
                    self.state = start.clone();
                    self.scopes.push(HashMap::new());
                    if let PatternKind::Variant { bindings: Some(bindings), .. } = &arm.pattern.kind {
                        for (name, span) in bindings {
                            if name != "_" {
                                self.declare_binding(name, *span, &owner);
                            }
                        }
                    }
                    match &arm.body {
                        ArmBody::Expr(x) => self.expr(x, consume),
                        ArmBody::Block(b) => self.value_block(b, consume),
                    }
                    self.scopes.pop();
                    end = join(end, self.state.take());
                }
                self.state = if arms.is_empty() { start } else { end };
            }
            ExprKind::Closure(c) | ExprKind::Spawn(c) => self.closure(e, c),
            ExprKind::ChanNew { cap, .. } => {
                if let Some(cap) = cap {
                    self.expr(cap, false);
                }
            }
            ExprKind::Send { chan, value } => {
                self.expr(chan, false);
                self.expr(value, true);
            }
            ExprKind::Recv(chan) => self.expr(chan, false),
            ExprKind::Scope(body) => {
                self.scope_borrows.push(HashSet::new());
                self.block(body);
                self.scope_borrows.pop();
            }
            ExprKind::Select(arms) => {
                // Every channel and value is evaluated first; a value to send
                // may have been sent, whichever case runs.
                for arm in arms {
                    match &arm.kind {
                        SelectKind::Recv { chan, .. } => self.expr(chan, false),
                        SelectKind::Send { chan, value } => {
                            self.expr(chan, false);
                            self.expr(value, true);
                        }
                        SelectKind::After(ms) => self.expr(ms, false),
                    }
                }
                let start = self.state.clone();
                let mut end: State = None;
                for arm in arms {
                    self.state = start.clone();
                    self.scopes.push(HashMap::new());
                    if let SelectKind::Recv { binding: Some((name, span)), .. } = &arm.kind {
                        if name != "_" {
                            let ty = self.local_ty(*span);
                            self.declare(name, span.start, ty, Access::Owned);
                        }
                    }
                    match &arm.body {
                        ArmBody::Expr(x) => self.expr(x, false),
                        ArmBody::Block(b) => self.block(b),
                    }
                    self.scopes.pop();
                    end = join(end, self.state.take());
                }
                self.state = if arms.is_empty() { start } else { end };
            }
        }
    }

    /// Arguments, moved into `own` parameters and borrowed by the others.
    fn args(&mut self, args: &[Arg]) {
        for arg in args {
            let mode = self.info.arg_modes.get(&arg.expr.id).copied().unwrap_or(Mode::Read);
            self.expr(&arg.expr, mode == Mode::Own);
        }
    }

    /// `x.a.b` as the variable's name and the fields; `None` for anything else.
    fn field_path(&self, e: &Expr) -> Option<(String, Vec<String>)> {
        match &e.kind {
            ExprKind::Ident(name) => Some((name.clone(), Vec::new())),
            ExprKind::Field(base, field, _) if !self.info.variant_refs.contains_key(&e.id) => {
                let (root, mut path) = self.field_path(base)?;
                path.push(field.clone());
                Some((root, path))
            }
            _ => None,
        }
    }

    /// Who owns what `match` or `if let` binds out of `e`.
    fn scrutinee(&self, e: &Expr) -> Scrutinee {
        let is_place = |e: &Expr| {
            let mut cur = e;
            loop {
                match &cur.kind {
                    ExprKind::Ident(name) => return self.lookup(name).is_some(),
                    ExprKind::Field(base, ..) if !self.info.variant_refs.contains_key(&cur.id) => cur = base,
                    ExprKind::Index(base, _) => cur = base,
                    _ => return false,
                }
            }
        };
        if !is_place(e) {
            return Scrutinee::Temporary;
        }
        match self.field_path(e) {
            Some((root, path)) => {
                let key = self.lookup(&root).unwrap();
                let b = &self.bindings[&key];
                if b.access == Access::Owned && b.scope >= self.barrier {
                    Scrutinee::Owned(key, path)
                } else {
                    Scrutinee::Borrowed
                }
            }
            None => Scrutinee::Borrowed, // an item of a list
        }
    }

    fn declare_binding(&mut self, name: &str, span: Span, scrutinee: &Scrutinee) {
        let ty = self.local_ty(span);
        let access = match scrutinee {
            Scrutinee::Borrowed => Access::Borrowed(Borrow::MatchBinding),
            _ => Access::Owned,
        };
        self.declare(name, span.start, ty, access);
        if let Scrutinee::Owned(key, path) = scrutinee {
            self.bindings.get_mut(&span.start).unwrap().parent = Some((*key, path.clone()));
        }
    }

    /// `x`, `x.f` or `x[i]`: a use of `x`, and with `consume` a move.
    fn place(&mut self, e: &Expr, consume: bool) {
        let mut path = Vec::new();
        let mut cur = e;
        let root = loop {
            match &cur.kind {
                ExprKind::Ident(name) => break name,
                ExprKind::Field(base, field, _) if !self.info.variant_refs.contains_key(&cur.id) => {
                    path.push(field.clone());
                    cur = base;
                }
                ExprKind::Index(base, index) => {
                    self.expr(index, false);
                    path.push("[]".to_string());
                    cur = base;
                }
                // A temporary: its parts can be moved out.
                _ => {
                    self.expr(cur, false);
                    return;
                }
            }
        };
        let Some(key) = self.lookup(root) else { return }; // a constant
        path.reverse();
        self.check_not_moved(key, root, &path, e.span);
        if !consume || self.is_copy(self.info.ty(e)) {
            return;
        }
        let binding = &self.bindings[&key];
        let captured = binding.scope < self.barrier;
        let text = show(root, &path);
        // Which item would move is only known at run time.
        if path.iter().any(|p| p == "[]") {
            self.error(
                (e.span.start, key),
                Diag::new(format!("cannot move an item out of `{root}`: `{text}`"), e.span)
                    .with_help(format!("clone it: `{text}.clone()`, or pass it where a borrow is enough")),
            );
            return;
        }
        let help = match binding.access {
            _ if captured => format!("a closure only borrows `{root}`; clone it: `{text}.clone()`"),
            Access::Owned if self.iterating.iter().any(|(k, p)| *k == key && overlaps(p, &path)) => {
                format!("the loop borrows `{text}` while it runs; clone it, or move it after the loop")
            }
            Access::Owned if self.scope_borrows.iter().any(|b| b.contains(&key)) => {
                format!("a task of the `scope` borrows `{root}` until the scope ends; move it after the scope, or clone it")
            }
            Access::Owned => {
                let parent = binding.parent.clone();
                if let Some(state) = &mut self.state {
                    state.entry((key, path)).or_insert(e.span);
                    if let Some((parent, mut parent_path)) = parent {
                        parent_path.push(PART.to_string());
                        state.entry((parent, parent_path)).or_insert(e.span);
                    }
                }
                return;
            }
            Access::Borrowed(Borrow::Param) => {
                format!("`{root}` is borrowed from the caller; take it as `{root}: own {}` to move it, or clone it: `{text}.clone()`", binding.ty)
            }
            Access::Borrowed(Borrow::MutParam) => format!("`{root}` is a `mut` borrow; clone it: `{text}.clone()`"),
            Access::Borrowed(Borrow::LoopVar) => {
                format!("`{root}` borrows an item of the list; clone it: `{text}.clone()`, or loop with `for {root} in own ...` to own the items")
            }
            Access::Borrowed(Borrow::MatchBinding) => {
                format!("`{root}` borrows part of the matched value; clone it: `{text}.clone()`")
            }
        };
        let message = if !captured && binding.access == Access::Owned && self.scope_borrows.iter().any(|b| b.contains(&key)) {
            format!("cannot move `{text}` while a task borrows it")
        } else if !captured && binding.access == Access::Owned {
            format!("cannot move `{text}` while iterating over it")
        } else if path.is_empty() {
            format!("cannot move out of `{root}`, which is borrowed")
        } else {
            format!("cannot move `{text}` out of `{root}`, which is borrowed")
        };
        self.error((e.span.start, key), Diag::new(message, e.span).with_help(help));
    }

    /// A closure uses its captures where it is created (borrowing or copying
    /// them); its body is checked like a function whose captures are borrowed.
    fn closure(&mut self, e: &Expr, c: &Closure) {
        let info = &self.info.closures[&e.id];
        for ((name, ty), by_ref) in info.captures.iter().zip(&info.by_ref) {
            if let Some(key) = self.lookup(name) {
                self.check_not_moved(key, name, &[], e.span);
                // A task owns what it does not borrow: the variable moves into it.
                if info.task && !by_ref && !self.is_copy(ty) {
                    self.move_into_task(key, name, e.span);
                }
                // What a task of a `scope` borrows cannot move until the scope ends.
                if info.task && *by_ref {
                    if let Some(borrows) = self.scope_borrows.last_mut() {
                        borrows.insert(key);
                    }
                }
            }
        }
        let saved_state = self.state.replace(HashMap::new());
        let saved_barrier = std::mem::replace(&mut self.barrier, self.scopes.len());
        let saved_loops = std::mem::take(&mut self.loops);
        let saved_tries = std::mem::take(&mut self.tries);
        let saved_iterating = std::mem::take(&mut self.iterating);
        self.scopes.push(HashMap::new());
        for (p, (_, mode, ty)) in c.params.iter().zip(&info.params) {
            self.declare(&p.name, p.span.start, ty.clone(), param_access(*mode));
        }
        // Inside a task, what moved in is owned by the task.
        if info.task {
            for ((name, ty), by_ref) in info.captures.iter().zip(&info.by_ref) {
                if !by_ref {
                    self.synthetic += 1;
                    self.declare(name, self.synthetic, ty.clone(), Access::Owned);
                }
            }
        }
        self.block(&c.body);
        self.scopes.pop();
        self.state = saved_state;
        self.barrier = saved_barrier;
        self.loops = saved_loops;
        self.tries = saved_tries;
        self.iterating = saved_iterating;
    }
}

impl<'a> Owner<'a> {
    /// Moves a variable into a spawned task.
    fn move_into_task(&mut self, key: usize, name: &str, span: Span) {
        let binding = &self.bindings[&key];
        if binding.access == Access::Owned && binding.scope >= self.barrier {
            if let Some(state) = &mut self.state {
                state.entry((key, Vec::new())).or_insert(span);
            }
            return;
        }
        let help = if binding.access == Access::Borrowed(Borrow::LoopVar) {
            format!("a task owns what it uses: loop with `for {name} in own ...` to own the items, or clone it first (`let copy = {name}.clone()`)")
        } else {
            format!("a task owns what it uses; clone it first (`let copy = {name}.clone()`) and use the copy, or use a `scope` to borrow it")
        };
        self.error((span.start, key), Diag::new(format!("cannot move `{name}` into a task, because it is borrowed"), span).with_help(help));
    }
}

fn param_access(mode: Mode) -> Access {
    match mode {
        Mode::Own => Access::Owned,
        Mode::Read => Access::Borrowed(Borrow::Param),
        Mode::Mut => Access::Borrowed(Borrow::MutParam),
    }
}
