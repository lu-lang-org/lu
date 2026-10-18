//! Generic expansion (monomorphisation).
//!
//! After the checker has validated a program with its generic declarations
//! (their bodies checked once, with type parameters abstract), this pass
//! produces an equivalent program without generics: every instantiation that
//! is used (`max[int]`, `Stack[str]`...) becomes a concrete copy of its
//! declaration, named with a mangled name (`max__i`, `Stack__s`) that user
//! code cannot write, since identifiers containing `__` are reserved. Uses
//! are rewritten to those names. The expanded program then goes through the
//! checker again and on to code generation, which never see generics.
//!
//! The type arguments of each use come from the checker (`Info::inst_args`);
//! inside a generic body they mention its type parameters, which are replaced
//! by the arguments of the instantiation being expanded.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::ast::*;
use crate::checker::{Coercion, ExpansionHints, Handle, Info, Ty};
use crate::diag::Span;

/// More instantiations than this, or type arguments nested deeper than this,
/// mean runaway recursion such as `f[T]` calling `f[[]T]`.
const MAX_INSTANTIATIONS: usize = 10_000;
const MAX_TYPE_DEPTH: usize = 32;
const MAX_TYPE_SIZE: usize = 256;

type Env = HashMap<String, Ty>;

enum Request {
    Fn(String, Vec<Ty>),
    Type(String, Vec<Ty>),
    /// A method of a generic type, for one instantiation: (type, arguments, method).
    Method(String, Vec<Ty>, String),
}

struct Mono<'a> {
    info: &'a Info,
    generic_fns: HashMap<String, &'a FnDecl>,
    generic_structs: HashMap<String, &'a StructDecl>,
    generic_enums: HashMap<String, &'a EnumDecl>,
    generic_ifaces: HashMap<String, &'a InterfaceDecl>,
    /// Methods of generic types, by type name.
    generic_methods: HashMap<String, Vec<&'a FnDecl>>,
    requested: HashSet<String>,
    queue: VecDeque<Request>,
    items: Vec<Item>,
    next_id: NodeId,
    /// Set when the expansion runs away; reported at the end.
    runaway: Option<String>,
    /// The conversions of the generic program, by expanded expression.
    hints: ExpansionHints,
}

pub fn expand(program: &Program, info: &Info) -> Result<(Program, ExpansionHints), String> {
    let mut mono = Mono {
        info,
        generic_fns: HashMap::new(),
        generic_structs: HashMap::new(),
        generic_enums: HashMap::new(),
        generic_ifaces: HashMap::new(),
        generic_methods: HashMap::new(),
        requested: HashSet::new(),
        queue: VecDeque::new(),
        items: Vec::new(),
        next_id: 0,
        runaway: None,
        hints: ExpansionHints::default(),
    };
    for item in &program.items {
        match item {
            Item::Fn(f) if f.receiver.is_none() && !f.type_params.is_empty() => {
                mono.generic_fns.insert(f.name.clone(), f);
            }
            Item::Struct(s) if !s.type_params.is_empty() => {
                mono.generic_structs.insert(s.name.clone(), s);
            }
            Item::Enum(e) if !e.type_params.is_empty() => {
                mono.generic_enums.insert(e.name.clone(), e);
            }
            Item::Interface(i) if !i.type_params.is_empty() => {
                mono.generic_ifaces.insert(i.name.clone(), i);
            }
            _ => {}
        }
    }
    for item in &program.items {
        if let Item::Fn(f) = item {
            if let Some(recv) = &f.receiver {
                if let TypeKind::App(name, _) = &recv.ty.kind {
                    mono.generic_methods.entry(name.clone()).or_default().push(f);
                }
            }
        }
    }

    // Everything that is not generic is kept, with its uses rewritten.
    let env = Env::new();
    for item in &program.items {
        let kept = match item {
            Item::Fn(f) if !f.type_params.is_empty() => continue,
            Item::Fn(f) if f.receiver.as_ref().is_some_and(|r| matches!(r.ty.kind, TypeKind::App(..))) => continue,
            Item::Struct(s) if !s.type_params.is_empty() => continue,
            Item::Enum(e) if !e.type_params.is_empty() => continue,
            Item::Interface(i) if !i.type_params.is_empty() => continue,
            Item::Interface(i) => Item::Interface(mono.interface_decl(i, &env, i.name.clone())),
            Item::Fn(f) => Item::Fn(mono.fn_decl(f, &env, f.name.clone(), None)),
            Item::Struct(s) => Item::Struct(mono.struct_decl(s, &env, s.name.clone())),
            Item::Enum(e) => Item::Enum(mono.enum_decl(e, &env, e.name.clone())),
            Item::Const(c) => Item::Const(ConstDecl {
                name: c.name.clone(),
                name_span: c.name_span,
                ty: c.ty.as_ref().map(|t| mono.type_expr(t, &env)),
                value: mono.expr(&c.value, &env),
            }),
            Item::Import { path, span } => Item::Import { path: path.clone(), span: *span },
            Item::Agent(_) => unreachable!("agents are expanded before checking"),
        };
        mono.items.push(kept);
    }

    let mut count = 0;
    while let Some(request) = mono.queue.pop_front() {
        count += 1;
        if count > MAX_INSTANTIATIONS {
            return Err(format!(
                "error: more than {MAX_INSTANTIATIONS} generic instantiations; a generic function probably calls itself with ever larger types"
            ));
        }
        mono.instantiate(request);
        if mono.runaway.is_some() {
            break;
        }
    }
    if let Some(message) = mono.runaway {
        return Err(message);
    }
    Ok((Program { items: mono.items, std_from: program.std_from }, mono.hints))
}

/// How many parts a type has: `int` is 1, `Pair[int, []str]` is 4.
fn size(ty: &Ty) -> usize {
    1 + match ty {
        Ty::List(t) | Ty::Optional(t) | Ty::Handle(_, t) => size(t),
        Ty::Result(t, e) => size(t) + size(e),
        Ty::Map(k, v) => size(k) + size(v),
        Ty::Struct(_, args) | Ty::Enum(_, args) | Ty::Iface(_, args) => args.iter().map(size).sum(),
        Ty::Fn(params, ret) => params.iter().map(|(_, t)| size(t)).sum::<usize>() + size(ret),
        _ => 0,
    }
}

/// How deeply a type nests: `int` is 1, `[][]int` is 3.
fn depth(ty: &Ty) -> usize {
    1 + match ty {
        Ty::List(t) | Ty::Optional(t) | Ty::Handle(_, t) => depth(t),
        Ty::Result(t, e) => depth(t).max(depth(e)),
        Ty::Map(k, v) => depth(k).max(depth(v)),
        Ty::Struct(_, args) | Ty::Enum(_, args) | Ty::Iface(_, args) => args.iter().map(depth).max().unwrap_or(0),
        Ty::Fn(params, ret) => params.iter().map(|(_, t)| depth(t)).max().unwrap_or(0).max(depth(ret)),
        _ => 0,
    }
}

/// A short code for a concrete type, used in mangled names. Every code is
/// self-delimiting, so concatenating them stays unambiguous.
fn type_code(ty: &Ty) -> String {
    match ty {
        Ty::Int => "i".into(),
        Ty::Bool => "b".into(),
        Ty::Str => "s".into(),
        Ty::Unit => "v".into(),
        Ty::ErrorT => "e".into(),
        Ty::Json => "j".into(),
        Ty::List(t) => format!("L{}", type_code(t)),
        Ty::Optional(t) => format!("O{}", type_code(t)),
        Ty::Result(t, e) => format!("R{}{}", type_code(t), type_code(e)),
        Ty::Handle(h, t) => format!("H{}{}", handle_code(*h), type_code(t)),
        Ty::Map(k, v) => format!("M{}{}", type_code(k), type_code(v)),
        Ty::Struct(name, args) | Ty::Enum(name, args) | Ty::Iface(name, args) => {
            let full = if args.is_empty() { name.clone() } else { mangle(name, args) };
            format!("T{}{full}", full.len())
        }
        // `F`, the parameter count, a mode letter and code per parameter, the result.
        Ty::Fn(params, ret) => {
            let codes: String = params.iter().map(|(m, t)| format!("{}{}", mode_code(*m), type_code(t))).collect();
            format!("F{}{codes}{}", params.len(), type_code(ret))
        }
        Ty::Param(_) | Ty::Var(_) | Ty::Never | Ty::Error => unreachable!("not a concrete type: {ty:?}"),
    }
}

pub fn handle_code(h: Handle) -> char {
    match h {
        Handle::Chan => 'c',
        Handle::Task => 't',
        Handle::Mutex => 'm',
        Handle::Shared => 's',
        Handle::Atomic => 'a',
    }
}

fn mode_code(mode: Mode) -> char {
    match mode {
        Mode::Read => 'r',
        Mode::Mut => 'm',
        Mode::Own => 'o',
    }
}

/// The name of an instantiation: `max__i` for `max[int]`.
fn mangle(name: &str, args: &[Ty]) -> String {
    let codes: String = args.iter().map(type_code).collect();
    format!("{name}__{codes}")
}

impl<'a> Mono<'a> {
    fn fresh_id(&mut self) -> NodeId {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// The name to use for a generic declaration with these arguments,
    /// requesting its expansion the first time.
    fn request(&mut self, name: &str, args: Vec<Ty>, is_fn: bool) -> String {
        if self.too_large(name, &args) {
            return format!("{name}__runaway");
        }
        let mangled = mangle(name, &args);
        if self.requested.insert(mangled.clone()) {
            let request = if is_fn { Request::Fn(name.to_string(), args) } else { Request::Type(name.to_string(), args) };
            self.queue.push_back(request);
        }
        mangled
    }

    fn instantiate(&mut self, request: Request) {
        match request {
            Request::Fn(name, args) => {
                let f = self.generic_fns[&name];
                let env = params_env(f.type_params.iter().map(|p| &p.name), &args);
                let item = Item::Fn(self.fn_decl(f, &env, mangle(&name, &args), None));
                self.items.push(item);
            }
            Request::Type(name, args) => {
                let mangled = mangle(&name, &args);
                if let Some(i) = self.generic_ifaces.get(&name).copied() {
                    let env = params_env(i.type_params.iter().map(|p| &p.name), &args);
                    let item = Item::Interface(self.interface_decl(i, &env, mangled.clone()));
                    self.items.push(item);
                } else if let Some(s) = self.generic_structs.get(&name).copied() {
                    let env = params_env(s.type_params.iter().map(|p| &p.name), &args);
                    let item = Item::Struct(self.struct_decl(s, &env, mangled.clone()));
                    self.items.push(item);
                } else {
                    let e = self.generic_enums[&name];
                    let env = params_env(e.type_params.iter().map(|p| &p.name), &args);
                    let item = Item::Enum(self.enum_decl(e, &env, mangled.clone()));
                    self.items.push(item);
                }
            }
            // Methods are expanded only when called, so a method returning a
            // larger type (`W[W[T]]`) does not expand forever.
            Request::Method(type_name, args, method) => {
                let mangled = self.request(&type_name, args.clone(), false);
                let m = self.generic_methods[&type_name].iter().find(|m| m.name == method).copied().unwrap();
                let receiver = m.receiver.as_ref().unwrap();
                let TypeKind::App(_, recv_args) = &receiver.ty.kind else { unreachable!() };
                let names: Vec<&String> = recv_args
                    .iter()
                    .filter_map(|a| match &a.kind {
                        TypeKind::Named(n) => Some(n),
                        _ => None,
                    })
                    .collect();
                let env = params_env(names.into_iter(), &args);
                let recv_ty = TypeExpr { kind: TypeKind::Named(mangled), span: receiver.ty.span };
                let item = Item::Fn(self.fn_decl(m, &env, m.name.clone(), Some(recv_ty)));
                self.items.push(item);
            }
        }
    }

    /// Requests the method of a generic type that a call on `receiver` uses.
    fn request_method(&mut self, receiver: &Expr, method: &str, env: &Env) {
        let ty = self.info.ty(receiver).subst(env);
        self.request_method_of(&ty, method);
    }

    /// Whether type arguments grew past the limits; if so, records the error.
    fn too_large(&mut self, name: &str, args: &[Ty]) -> bool {
        let too_deep = args.iter().map(depth).max().unwrap_or(0) > MAX_TYPE_DEPTH;
        let too_big = args.iter().map(size).sum::<usize>() > MAX_TYPE_SIZE;
        if too_deep || too_big {
            self.runaway.get_or_insert_with(|| {
                format!("error: the type arguments of `{name}` grow too large (deeper than {MAX_TYPE_DEPTH} levels or bigger than {MAX_TYPE_SIZE} parts); a generic function probably calls itself with ever larger types")
            });
        }
        too_deep || too_big
    }

    fn request_method_of(&mut self, ty: &Ty, method: &str) {
        let (Ty::Struct(name, args) | Ty::Enum(name, args)) = ty.clone() else { return };
        let is_generic_method = self.generic_methods.get(&name).is_some_and(|ms| ms.iter().any(|m| m.name == method));
        if args.is_empty() || !is_generic_method || self.too_large(&name, &args) {
            return;
        }
        let key = format!("{}.{method}", mangle(&name, &args));
        if self.requested.insert(key) {
            self.queue.push_back(Request::Method(name, args, method.to_string()));
        }
    }

    // ------------------------------------------------------------- types

    /// The concrete type a type expression denotes in `env`.
    fn ty_of(&self, ty: &TypeExpr, env: &Env) -> Ty {
        match &ty.kind {
            TypeKind::Named(name) => match name.as_str() {
                "int" => Ty::Int,
                "bool" => Ty::Bool,
                "str" => Ty::Str,
                "Error" => Ty::ErrorT,
                "Json" => Ty::Json,
                "Task" => Ty::Handle(Handle::Task, Box::new(Ty::Unit)),
                n if env.contains_key(n) => env[n].clone(),
                n if self.info.enums.contains_key(n) => Ty::Enum(n.to_string(), Vec::new()),
                n if self.info.interfaces.contains_key(n) => Ty::Iface(n.to_string(), Vec::new()),
                n => Ty::Struct(n.to_string(), Vec::new()),
            },
            TypeKind::App(name, args) if Handle::from_name(name).is_some() => {
                Ty::Handle(Handle::from_name(name).unwrap(), Box::new(self.ty_of(&args[0], env)))
            }
            TypeKind::App(name, args) => {
                let args: Vec<Ty> = args.iter().map(|a| self.ty_of(a, env)).collect();
                if self.info.enums.contains_key(name) {
                    Ty::Enum(name.clone(), args)
                } else if self.info.interfaces.contains_key(name) {
                    Ty::Iface(name.clone(), args)
                } else {
                    Ty::Struct(name.clone(), args)
                }
            }
            TypeKind::List(t) => Ty::List(Box::new(self.ty_of(t, env))),
            TypeKind::Optional(t) => Ty::Optional(Box::new(self.ty_of(t, env))),
            TypeKind::Result(t, e) => Ty::Result(
                Box::new(t.as_ref().map_or(Ty::Unit, |t| self.ty_of(t, env))),
                Box::new(e.as_ref().map_or(Ty::ErrorT, |e| self.ty_of(e, env))),
            ),
            TypeKind::Map(k, v) => Ty::Map(Box::new(self.ty_of(k, env)), Box::new(self.ty_of(v, env))),
            TypeKind::Fn(params, ret) => Ty::Fn(
                params.iter().map(|(m, t)| (*m, self.ty_of(t, env))).collect(),
                Box::new(ret.as_ref().map_or(Ty::Unit, |r| self.ty_of(r, env))),
            ),
        }
    }

    /// A type expression for a concrete type, requesting the instantiations it names.
    fn type_expr_of(&mut self, ty: &Ty, span: Span) -> TypeExpr {
        let kind = match ty {
            Ty::Int => TypeKind::Named("int".into()),
            Ty::Bool => TypeKind::Named("bool".into()),
            Ty::Str => TypeKind::Named("str".into()),
            Ty::ErrorT => TypeKind::Named("Error".into()),
            Ty::Json => TypeKind::Named("Json".into()),
            Ty::Struct(name, args) | Ty::Enum(name, args) | Ty::Iface(name, args) if args.is_empty() => TypeKind::Named(name.clone()),
            Ty::Struct(name, args) | Ty::Enum(name, args) | Ty::Iface(name, args) => TypeKind::Named(self.request(name, args.clone(), false)),
            Ty::List(t) => TypeKind::List(Box::new(self.type_expr_of(t, span))),
            Ty::Optional(t) => TypeKind::Optional(Box::new(self.type_expr_of(t, span))),
            Ty::Result(t, e) => TypeKind::Result(
                if **t == Ty::Unit { None } else { Some(Box::new(self.type_expr_of(t, span))) },
                if **e == Ty::ErrorT { None } else { Some(Box::new(self.type_expr_of(e, span))) },
            ),
            Ty::Map(k, v) => TypeKind::Map(Box::new(self.type_expr_of(k, span)), Box::new(self.type_expr_of(v, span))),
            Ty::Handle(Handle::Task, t) if **t == Ty::Unit => TypeKind::Named("Task".into()),
            Ty::Handle(h, t) => TypeKind::App(h.name().to_string(), vec![self.type_expr_of(t, span)]),
            Ty::Fn(params, ret) => TypeKind::Fn(
                params.iter().map(|(m, t)| (*m, self.type_expr_of(t, span))).collect(),
                if **ret == Ty::Unit { None } else { Some(Box::new(self.type_expr_of(ret, span))) },
            ),
            other => unreachable!("not a concrete type: {other:?}"),
        };
        TypeExpr { kind, span }
    }

    fn type_expr(&mut self, ty: &TypeExpr, env: &Env) -> TypeExpr {
        let concrete = self.ty_of(ty, env);
        self.type_expr_of(&concrete, ty.span)
    }

    /// Concrete type arguments of a use, from the checker, in `env`.
    fn args_of(&self, id: NodeId, env: &Env) -> Vec<Ty> {
        self.info.inst_args[&id].iter().map(|t| t.subst(env)).collect()
    }

    // ------------------------------------------------------ declarations

    fn fn_decl(&mut self, f: &FnDecl, env: &Env, name: String, recv_ty: Option<TypeExpr>) -> FnDecl {
        let receiver = f.receiver.as_ref().map(|r| Param {
            doc: None,
            name: r.name.clone(),
            mode: r.mode,
            ty: match &recv_ty {
                Some(t) => t.clone(),
                None => self.type_expr(&r.ty, env),
            },
            span: r.span,
        });
        let params = f
            .params
            .iter()
            .map(|p| Param { name: p.name.clone(), doc: p.doc.clone(), mode: p.mode, ty: self.type_expr(&p.ty, env), span: p.span })
            .collect();
        FnDecl {
            doc: f.doc.clone(),
            is_tool: f.is_tool,
            name,
            name_span: f.name_span,
            type_params: Vec::new(),
            receiver,
            params,
            ret: f.ret.as_ref().map(|t| self.type_expr(t, env)),
            body: self.block(&f.body, env),
        }
    }

    fn fields(&mut self, fields: &[FieldDecl], env: &Env) -> Vec<FieldDecl> {
        fields
            .iter()
            .map(|f| FieldDecl { name: f.name.clone(), doc: f.doc.clone(), ty: self.type_expr(&f.ty, env), span: f.span })
            .collect()
    }

    fn struct_decl(&mut self, s: &StructDecl, env: &Env, name: String) -> StructDecl {
        StructDecl {
            doc: s.doc.clone(),
            name,
            name_span: s.name_span,
            type_params: Vec::new(),
            is_copy: s.is_copy,
            fields: self.fields(&s.fields, env),
        }
    }

    fn interface_decl(&mut self, i: &InterfaceDecl, env: &Env, name: String) -> InterfaceDecl {
        let methods = i
            .methods
            .iter()
            .map(|m| InterfaceMethod {
                name: m.name.clone(),
                span: m.span,
                mode: m.mode,
                params: m
                    .params
                    .iter()
                    .map(|p| Param { name: p.name.clone(), doc: p.doc.clone(), mode: p.mode, ty: self.type_expr(&p.ty, env), span: p.span })
                    .collect(),
                ret: m.ret.as_ref().map(|t| self.type_expr(t, env)),
            })
            .collect();
        InterfaceDecl { name, name_span: i.name_span, type_params: Vec::new(), methods }
    }

    fn enum_decl(&mut self, e: &EnumDecl, env: &Env, name: String) -> EnumDecl {
        let variants = e
            .variants
            .iter()
            .map(|v| VariantDecl { name: v.name.clone(), span: v.span, fields: self.fields(&v.fields, env) })
            .collect();
        EnumDecl { name, name_span: e.name_span, type_params: Vec::new(), variants }
    }

    // -------------------------------------------------------- statements

    fn block(&mut self, b: &Block, env: &Env) -> Block {
        Block { stmts: b.stmts.iter().map(|s| self.stmt(s, env)).collect(), span: b.span }
    }

    fn stmt(&mut self, s: &Stmt, env: &Env) -> Stmt {
        match s {
            Stmt::Let { name, name_span, mutable, ty, value } => Stmt::Let {
                name: name.clone(),
                name_span: *name_span,
                mutable: *mutable,
                ty: ty.as_ref().map(|t| self.type_expr(t, env)),
                value: self.expr(value, env),
            },
            Stmt::Assign { target, op, value } => {
                Stmt::Assign { target: self.expr(target, env), op: *op, value: self.expr(value, env) }
            }
            Stmt::Expr(e) => Stmt::Expr(self.expr(e, env)),
            Stmt::Return(v, span) => Stmt::Return(v.as_ref().map(|e| self.expr(e, env)), *span),
            Stmt::Break(span) => Stmt::Break(*span),
            Stmt::Continue(span) => Stmt::Continue(*span),
            Stmt::For(f) => {
                let kind = match &f.kind {
                    ForKind::Infinite => ForKind::Infinite,
                    ForKind::Cond(c) => ForKind::Cond(self.expr(c, env)),
                    ForKind::Range { var, var_span, start, end } => ForKind::Range {
                        var: var.clone(),
                        var_span: *var_span,
                        start: self.expr(start, env),
                        end: self.expr(end, env),
                    },
                    ForKind::Each { var, var_span, owned, iter } => ForKind::Each {
                        var: var.clone(),
                        var_span: *var_span,
                        owned: *owned,
                        iter: self.expr(iter, env),
                    },
                };
                Stmt::For(ForStmt { kind, body: self.block(&f.body, env) })
            }
        }
    }

    // ------------------------------------------------------- expressions

    fn args(&mut self, args: &[Arg], env: &Env) -> Vec<Arg> {
        args.iter().map(|a| Arg { mut_mark: a.mut_mark, expr: self.expr(&a.expr, env) }).collect()
    }

    /// The base of `Enum.Variant`: the enum's concrete name when it is generic.
    fn variant_base(&mut self, e: &Expr, base: &Expr, env: &Env) -> Expr {
        let name = match &base.kind {
            ExprKind::Ident(name) | ExprKind::TypePath(name, _) => name,
            _ => unreachable!(),
        };
        let concrete = if self.generic_enums.contains_key(name) {
            let args = self.args_of(e.id, env);
            self.request(name, args, false)
        } else {
            name.clone()
        };
        Expr { id: self.fresh_id(), kind: ExprKind::Ident(concrete), span: base.span }
    }

    fn expr(&mut self, e: &Expr, env: &Env) -> Expr {
        let is_variant = self.info.variant_refs.contains_key(&e.id);
        // A value used as an interface value needs every method of the interface.
        if let Some(Ty::Iface(iface, _)) = self.info.coercions.get(&e.id).and_then(Coercion::iface) {
            let source = self.info.ty(e).subst(env);
            let methods: Vec<String> = self.info.interfaces[iface].methods.iter().map(|(m, _)| m.clone()).collect();
            for m in methods {
                self.request_method_of(&source, &m);
            }
        }
        let kind = match &e.kind {
            ExprKind::Int(v) => ExprKind::Int(*v),
            ExprKind::Bool(b) => ExprKind::Bool(*b),
            ExprKind::None => ExprKind::None,
            ExprKind::Ident(n) => ExprKind::Ident(n.clone()),
            ExprKind::TypePath(..) => unreachable!("the checker only allows type paths as variant bases"),
            ExprKind::Str(segments) => ExprKind::Str(
                segments
                    .iter()
                    .map(|s| match s {
                        StrSegment::Text(t) => StrSegment::Text(t.clone()),
                        StrSegment::Expr(x) => StrSegment::Expr(self.expr(x, env)),
                    })
                    .collect(),
            ),
            ExprKind::List(items) => ExprKind::List(items.iter().map(|x| self.expr(x, env)).collect()),
            ExprKind::Map(entries) => {
                ExprKind::Map(entries.iter().map(|(k, v)| (self.expr(k, env), self.expr(v, env))).collect())
            }
            ExprKind::Index(b, i) => ExprKind::Index(Box::new(self.expr(b, env)), Box::new(self.expr(i, env))),
            ExprKind::Unary(op, x) => ExprKind::Unary(*op, Box::new(self.expr(x, env))),
            ExprKind::Binary(op, l, r) => {
                ExprKind::Binary(*op, Box::new(self.expr(l, env)), Box::new(self.expr(r, env)))
            }
            ExprKind::Call { callee, callee_span, args, type_args } => {
                let generic = self.generic_fns.contains_key(callee) && !self.info.fn_calls.contains_key(&e.id);
                let callee_name = if generic {
                    let type_args = self.args_of(e.id, env);
                    self.request(callee, type_args, true)
                } else {
                    callee.clone()
                };
                // `Mutex[[]int]([])`: the type argument types the value.
                let type_args = if generic { Vec::new() } else { type_args.iter().map(|t| self.type_expr(t, env)).collect() };
                ExprKind::Call { callee: callee_name, callee_span: *callee_span, type_args, args: self.args(args, env) }
            }
            ExprKind::Field(base, field, span) if is_variant => {
                ExprKind::Field(Box::new(self.variant_base(e, base, env)), field.clone(), *span)
            }
            ExprKind::Field(base, field, span) => ExprKind::Field(Box::new(self.expr(base, env)), field.clone(), *span),
            ExprKind::MethodCall { args, .. } if self.info.lu_module_calls.contains_key(&e.id) => {
                let name = &self.info.lu_module_calls[&e.id];
                let callee = if self.generic_fns.contains_key(name) {
                    let type_args = self.args_of(e.id, env);
                    self.request(name, type_args, true)
                } else {
                    name.clone()
                };
                ExprKind::Call { callee, callee_span: e.span, type_args: Vec::new(), args: self.args(args, env) }
            }
            ExprKind::MethodCall { receiver, method, method_span, args } => {
                if !is_variant && !self.info.module_calls.contains(&e.id) {
                    self.request_method(receiver, method, env);
                }
                let receiver = if is_variant { self.variant_base(e, receiver, env) } else { self.expr(receiver, env) };
                ExprKind::MethodCall {
                    receiver: Box::new(receiver),
                    method: method.clone(),
                    method_span: *method_span,
                    args: self.args(args, env),
                }
            }
            ExprKind::StructLit { name, fields, .. } => {
                let name = if self.generic_structs.contains_key(name) {
                    let args = self.args_of(e.id, env);
                    self.request(name, args, false)
                } else {
                    name.clone()
                };
                let fields = fields
                    .iter()
                    .map(|f| FieldInit { name: f.name.clone(), value: self.expr(&f.value, env), span: f.span })
                    .collect();
                ExprKind::StructLit { name, type_args: Vec::new(), fields }
            }
            ExprKind::If { binding, cond, then, otherwise } => ExprKind::If {
                binding: binding.clone(),
                cond: Box::new(self.expr(cond, env)),
                then: self.block(then, env),
                otherwise: otherwise.as_ref().map(|o| {
                    Box::new(match o.as_ref() {
                        Else::Block(b) => Else::Block(self.block(b, env)),
                        Else::If(x) => Else::If(self.expr(x, env)),
                    })
                }),
            },
            ExprKind::Match { scrutinee, arms } => ExprKind::Match {
                scrutinee: Box::new(self.expr(scrutinee, env)),
                arms: arms
                    .iter()
                    .map(|a| Arm {
                        pattern: a.pattern.clone(),
                        body: match &a.body {
                            ArmBody::Expr(x) => ArmBody::Expr(self.expr(x, env)),
                            ArmBody::Block(b) => ArmBody::Block(self.block(b, env)),
                        },
                    })
                    .collect(),
            },
            ExprKind::Propagate(x) => {
                // The error may be converted to `Error` with its `message()`.
                if let Ty::Result(_, err) = self.info.ty(x).subst(env) {
                    self.request_method_of(&err, "message");
                }
                ExprKind::Propagate(Box::new(self.expr(x, env)))
            }
            ExprKind::Or { value, binding, handler } => ExprKind::Or {
                value: Box::new(self.expr(value, env)),
                binding: binding.clone(),
                handler: match handler {
                    OrHandler::Value(x) => OrHandler::Value(Box::new(self.expr(x, env))),
                    OrHandler::Block(b) => OrHandler::Block(self.block(b, env)),
                },
            },
            ExprKind::TryCatch { body, binding, handler } => ExprKind::TryCatch {
                body: self.block(body, env),
                binding: binding.clone(),
                handler: self.block(handler, env),
            },
            // The expansion keeps whether the closure escapes, as decided for the
            // generic code (a `T` parameter may become a function type).
            ExprKind::Spawn(c) => ExprKind::Spawn(Box::new(Closure {
                params: Vec::new(),
                escapes: Some(true),
                ret: None,
                body: self.block(&c.body, env),
            })),
            ExprKind::ChanNew { item, cap } => ExprKind::ChanNew {
                item: self.type_expr(item, env),
                cap: cap.as_ref().map(|c| Box::new(self.expr(c, env))),
            },
            ExprKind::Send { chan, value } => {
                ExprKind::Send { chan: Box::new(self.expr(chan, env)), value: Box::new(self.expr(value, env)) }
            }
            ExprKind::Recv(chan) => ExprKind::Recv(Box::new(self.expr(chan, env))),
            ExprKind::Scope(body) => ExprKind::Scope(self.block(body, env)),
            ExprKind::Select(arms) => ExprKind::Select(
                arms.iter()
                    .map(|arm| SelectArm {
                        kind: match &arm.kind {
                            SelectKind::Recv { binding, chan } => SelectKind::Recv { binding: binding.clone(), chan: self.expr(chan, env) },
                            SelectKind::Send { chan, value } => SelectKind::Send { chan: self.expr(chan, env), value: self.expr(value, env) },
                            SelectKind::After(ms) => SelectKind::After(self.expr(ms, env)),
                        },
                        body: match &arm.body {
                            ArmBody::Expr(x) => ArmBody::Expr(self.expr(x, env)),
                            ArmBody::Block(b) => ArmBody::Block(self.block(b, env)),
                        },
                        span: arm.span,
                    })
                    .collect(),
            ),
            ExprKind::Closure(c) => ExprKind::Closure(Box::new(Closure {
                params: c
                    .params
                    .iter()
                    .map(|p| ClosureParam {
                        name: p.name.clone(),
                        mode: p.mode,
                        ty: p.ty.as_ref().map(|t| self.type_expr(t, env)),
                        span: p.span,
                    })
                    .collect(),
                escapes: Some(self.info.closures[&e.id].escaping),
                ret: c.ret.as_ref().map(|t| self.type_expr(t, env)),
                body: self.block(&c.body, env),
            })),
        };
        let id = self.fresh_id();
        if let Some(c) = self.info.coercions.get(&e.id) {
            self.hints.coercions.insert(id, c.kind());
        }
        if let Some(t) = self.info.catch_types.get(&e.id) {
            let t = t.subst(env);
            self.request_method_of(&t, "message");
            self.hints.catch_types.insert(id, t);
        }
        Expr { id, kind, span: e.span }
    }
}

fn params_env<'b>(names: impl Iterator<Item = &'b String>, args: &[Ty]) -> Env {
    names.cloned().zip(args.iter().cloned()).collect()
}
