//! Type checker for Lu0. Collects every error it can find, then reports
//! them all, and produces the type information the code generator needs.

use std::collections::{HashMap, HashSet};
use std::fmt;

use crate::ast::*;
use crate::diag::{Diag, Span};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Ty {
    Int,
    Bool,
    Str,
    Unit,
    /// A struct, with type arguments if it is generic: `Stack[int]`.
    Struct(String, Vec<Ty>),
    /// An enum, with type arguments if it is generic.
    Enum(String, Vec<Ty>),
    /// An interface value (dynamic dispatch), with type arguments if generic.
    Iface(String, Vec<Ty>),
    /// A type parameter inside a generic declaration: `T`.
    Param(String),
    /// An inference variable, solved while checking one generic call.
    Var(u32),
    List(Box<Ty>),
    Optional(Box<Ty>),
    /// `map[K]V`
    Map(Box<Ty>, Box<Ty>),
    /// `T!E`: the value type (`Unit` for `!`) and the error type (`ErrorT`
    /// for the general `Error`).
    Result(Box<Ty>, Box<Ty>),
    /// `fn(A, mut B) -> R`: parameter modes and types, and the result (`Unit` for none).
    Fn(Vec<(Mode, Ty)>, Box<Ty>),
    /// A handle to a value shared between tasks: `chan[T]`, `Task[T]`,
    /// `Mutex[T]`, `Shared[T]`, `Atomic[int]`.
    Handle(Handle, Box<Ty>),
    /// The built-in `Error` type.
    ErrorT,
    /// `Json`: the text of any JSON value, kept as it is.
    Json,
    /// The type of expressions that never produce a value (`return`, `panic`).
    Never,
    /// Placeholder after an error, compatible with everything to avoid cascades.
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Handle {
    Chan,
    Task,
    Mutex,
    Shared,
    Atomic,
}

impl Handle {
    pub fn from_name(name: &str) -> Option<Handle> {
        Some(match name {
            "chan" => Handle::Chan,
            "Task" => Handle::Task,
            "Mutex" => Handle::Mutex,
            "Shared" => Handle::Shared,
            "Atomic" => Handle::Atomic,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Handle::Chan => "chan",
            Handle::Task => "Task",
            Handle::Mutex => "Mutex",
            Handle::Shared => "Shared",
            Handle::Atomic => "Atomic",
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Ty::Int => write!(f, "int"),
            Ty::Bool => write!(f, "bool"),
            Ty::Str => write!(f, "str"),
            Ty::Unit => write!(f, "no value"),
            Ty::Struct(name, args) | Ty::Enum(name, args) | Ty::Iface(name, args) if args.is_empty() => write!(f, "{name}"),
            Ty::Struct(name, args) | Ty::Enum(name, args) | Ty::Iface(name, args) => {
                let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
                write!(f, "{name}[{}]", args.join(", "))
            }
            Ty::Param(name) => write!(f, "{name}"),
            Ty::Var(_) => write!(f, "_"),
            Ty::List(inner) => write!(f, "[]{inner}"),
            Ty::Optional(inner) => write!(f, "?{inner}"),
            Ty::Map(k, v) => write!(f, "map[{k}]{v}"),
            Ty::Result(value, err) => {
                if **value != Ty::Unit {
                    write!(f, "{value}")?;
                }
                write!(f, "!")?;
                if **err != Ty::ErrorT {
                    write!(f, "{err}")?;
                }
                Ok(())
            }
            Ty::Fn(params, ret) => {
                let params: Vec<String> = params.iter().map(|(m, t)| format!("{}{t}", mode_prefix(*m))).collect();
                write!(f, "fn({})", params.join(", "))?;
                if **ret != Ty::Unit {
                    write!(f, " -> {ret}")?;
                }
                Ok(())
            }
            Ty::Handle(Handle::Task, inner) if **inner == Ty::Unit => write!(f, "Task"),
            Ty::Handle(h, inner) => write!(f, "{}[{inner}]", h.name()),
            Ty::ErrorT => write!(f, "Error"),
            Ty::Json => write!(f, "Json"),
            Ty::Never => write!(f, "never"),
            Ty::Error => write!(f, "<error>"),
        }
    }
}

impl Ty {
    fn is_error(&self) -> bool {
        matches!(self, Ty::Error)
    }

    /// `T!`: a `T` or the general `Error`.
    pub fn fallible(value: Ty) -> Ty {
        Ty::Result(Box::new(value), Box::new(Ty::ErrorT))
    }

    /// `!E` for any `E`: nothing, may fail.
    pub fn is_unit_result(&self) -> bool {
        matches!(self, Ty::Result(value, _) if **value == Ty::Unit)
    }

    /// Whether a value of type `self` can be used where `expected` is required.
    /// `Never` does not fit: an expression that never produces a value cannot
    /// be used as one (only `if`/`match` branches may diverge).
    fn fits(&self, expected: &Ty) -> bool {
        match (self, expected) {
            (Ty::Error, _) | (_, Ty::Error) => true,
            (Ty::List(a), Ty::List(b)) | (Ty::Optional(a), Ty::Optional(b)) => a.fits(b),
            (Ty::Result(a, e1), Ty::Result(b, e2)) => a.fits(b) && e1.fits(e2),
            (Ty::Handle(h1, a), Ty::Handle(h2, b)) => h1 == h2 && a.fits(b) && b.fits(a),
            (Ty::Map(k1, v1), Ty::Map(k2, v2)) => k1.fits(k2) && v1.fits(v2),
            (Ty::Fn(p1, r1), Ty::Fn(p2, r2)) => {
                p1.len() == p2.len() && p1.iter().zip(p2).all(|((m1, t1), (m2, t2))| m1 == m2 && t1.fits(t2) && t2.fits(t1)) && r1.fits(r2) && r2.fits(r1)
            }
            (Ty::Struct(n1, a1), Ty::Struct(n2, a2)) | (Ty::Enum(n1, a1), Ty::Enum(n2, a2)) | (Ty::Iface(n1, a1), Ty::Iface(n2, a2)) => {
                n1 == n2 && a1.len() == a2.len() && a1.iter().zip(a2).all(|(x, y)| x.fits(y))
            }
            (a, b) => a == b,
        }
    }

    /// The name of a user-defined type, if this is one.
    pub fn type_name(&self) -> Option<&str> {
        match self {
            Ty::Struct(name, _) | Ty::Enum(name, _) => Some(name),
            _ => None,
        }
    }

    fn has_value(&self) -> bool {
        !matches!(self, Ty::Unit | Ty::Never)
    }

    /// Replaces type parameters by their arguments.
    pub fn subst(&self, args: &HashMap<String, Ty>) -> Ty {
        match self {
            Ty::Param(name) => args.get(name).cloned().unwrap_or_else(|| self.clone()),
            Ty::Struct(name, a) => Ty::Struct(name.clone(), a.iter().map(|t| t.subst(args)).collect()),
            Ty::Enum(name, a) => Ty::Enum(name.clone(), a.iter().map(|t| t.subst(args)).collect()),
            Ty::Iface(name, a) => Ty::Iface(name.clone(), a.iter().map(|t| t.subst(args)).collect()),
            Ty::List(inner) => Ty::List(Box::new(inner.subst(args))),
            Ty::Optional(inner) => Ty::Optional(Box::new(inner.subst(args))),
            Ty::Result(value, err) => Ty::Result(Box::new(value.subst(args)), Box::new(err.subst(args))),
            Ty::Handle(h, inner) => Ty::Handle(*h, Box::new(inner.subst(args))),
            Ty::Map(k, v) => Ty::Map(Box::new(k.subst(args)), Box::new(v.subst(args))),
            Ty::Fn(ps, r) => Ty::Fn(ps.iter().map(|(m, t)| (*m, t.subst(args))).collect(), Box::new(r.subst(args))),
            other => other.clone(),
        }
    }

    fn has_vars(&self) -> bool {
        match self {
            Ty::Var(_) => true,
            Ty::Struct(_, a) | Ty::Enum(_, a) | Ty::Iface(_, a) => a.iter().any(Ty::has_vars),
            Ty::List(t) | Ty::Optional(t) | Ty::Handle(_, t) => t.has_vars(),
            Ty::Result(t, e) => t.has_vars() || e.has_vars(),
            Ty::Map(k, v) => k.has_vars() || v.has_vars(),
            Ty::Fn(ps, r) => ps.iter().any(|(_, t)| t.has_vars()) || r.has_vars(),
            _ => false,
        }
    }

    /// Whether an earlier error left `<error>` somewhere in this type.
    fn has_error(&self) -> bool {
        match self {
            Ty::Error => true,
            Ty::Struct(_, a) | Ty::Enum(_, a) | Ty::Iface(_, a) => a.iter().any(Ty::has_error),
            Ty::List(t) | Ty::Optional(t) | Ty::Handle(_, t) => t.has_error(),
            Ty::Result(t, e) => t.has_error() || e.has_error(),
            Ty::Map(k, v) => k.has_error() || v.has_error(),
            Ty::Fn(ps, r) => ps.iter().any(|(_, t)| t.has_error()) || r.has_error(),
            _ => false,
        }
    }
}

/// `I` for `?I` and `I!`, else the type itself.
fn peel_wrapper(ty: &Ty) -> &Ty {
    match ty {
        Ty::Optional(t) | Ty::Result(t, _) => t,
        other => other,
    }
}

/// Parameters that borrow a function: read-only, with a function type as
/// declared. Only those receive closures that do not escape.
fn fn_borrows(params: &[(String, Mode, Ty)]) -> Vec<bool> {
    params.iter().map(|(_, m, t)| *m == Mode::Read && matches!(t, Ty::Fn(..))).collect()
}

/// `` `name` `` for a named parameter, the position for a function value's.
fn show_param(name: &str) -> String {
    if name.starts_with(|c: char| c.is_ascii_digit()) { name.to_string() } else { format!("`{name}`") }
}

fn mode_prefix(mode: Mode) -> &'static str {
    match mode {
        Mode::Read => "",
        Mode::Mut => "mut ",
        Mode::Own => "own ",
    }
}

/// `fn [mut ]name(a: T, mut b: U) -> R`, for error messages.
fn show_sig(name: &str, m: &MethodSig) -> String {
    let recv = if m.recv_mode == Mode::Mut { "mut " } else { "" };
    let params: Vec<String> = m.sig.params.iter().map(|(n, mode, ty)| format!("{n}: {}{ty}", mode_prefix(*mode))).collect();
    let ret = if m.sig.ret == Ty::Unit { String::new() } else { format!(" -> {}", m.sig.ret) };
    format!("fn {recv}{name}({}){ret}", params.join(", "))
}

/// A method of a generic type, with the receiver's type arguments
/// substituted for the type parameters it declares.
pub fn instantiate_method(m: MethodSig, recv_ty: &Ty) -> MethodSig {
    let (Ty::Struct(_, args) | Ty::Enum(_, args)) = recv_ty else { return m };
    if m.sig.type_params.is_empty() {
        return m;
    }
    let names: Vec<String> = m.sig.type_params.iter().map(|(n, _)| n.clone()).collect();
    let map = param_map(&names, args);
    MethodSig {
        recv_mode: m.recv_mode,
        sig: FnSig {
            type_params: Vec::new(),
            params: m.sig.params.iter().map(|(n, mode, t)| (n.clone(), *mode, t.subst(&map))).collect(),
            ret: m.sig.ret.subst(&map),
        },
    }
}

/// A method signature with type parameters replaced.
pub fn instantiate_sig(m: &MethodSig, map: &HashMap<String, Ty>) -> MethodSig {
    MethodSig {
        recv_mode: m.recv_mode,
        sig: FnSig {
            type_params: Vec::new(),
            params: m.sig.params.iter().map(|(n, mode, t)| (n.clone(), *mode, t.subst(map))).collect(),
            ret: m.sig.ret.subst(map),
        },
    }
}

/// Whether two method signatures match, as an interface requires: same
/// receiver mode, parameter modes and types, and result (names may differ).
fn same_sig(a: &MethodSig, b: &MethodSig) -> bool {
    a.recv_mode == b.recv_mode
        && a.sig.ret == b.sig.ret
        && a.sig.params.len() == b.sig.params.len()
        && a.sig.params.iter().zip(&b.sig.params).all(|((_, ma, ta), (_, mb, tb))| ma == mb && ta == tb)
}

/// The built-in bounds, which are not interfaces.
fn is_builtin_bound(name: &str) -> bool {
    matches!(name, "Eq" | "Ordered" | "Hash" | "Clone")
}

/// A map from the parameters of a generic declaration to its arguments.
pub fn param_map(params: &[String], args: &[Ty]) -> HashMap<String, Ty> {
    params.iter().cloned().zip(args.iter().cloned()).collect()
}

#[derive(Debug, Clone)]
pub struct FnSig {
    /// Type parameters and their bounds (empty unless generic).
    pub type_params: Vec<(String, Vec<Ty>)>,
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
    /// Type parameter names (empty unless generic). Field types use them.
    pub params: Vec<String>,
    pub fields: Vec<(String, Ty)>,
    pub is_copy: bool,
    /// Doc comments of the struct and of each field, for JSON schemas.
    pub doc: Option<String>,
    pub field_docs: Vec<Option<String>>,
}

impl StructInfo {
    pub fn field(&self, name: &str) -> Option<&Ty> {
        self.fields.iter().find(|(n, _)| n == name).map(|(_, t)| t)
    }
}

#[derive(Debug, Clone)]
pub struct InterfaceInfo {
    /// Type parameter names (empty unless generic). Method signatures use them.
    pub params: Vec<String>,
    pub methods: Vec<(String, MethodSig)>,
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
    /// Type parameter names (empty unless generic). Field types use them.
    pub params: Vec<String>,
    pub variants: Vec<VariantInfo>,
}

impl InterfaceInfo {
    /// The declared signature of one of the interface's methods.
    pub fn methods_sig(&self, method: &str) -> &MethodSig {
        &self.methods.iter().find(|(n, _)| n == method).unwrap().1
    }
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
    pub interfaces: HashMap<String, InterfaceInfo>,
    /// Structs and enums, ordered so every type comes after the types it
    /// contains by value.
    pub type_order: Vec<String>,
    pub fns: HashMap<String, FnSig>,
    /// User methods, keyed by (type name, method name).
    pub methods: HashMap<(String, String), MethodSig>,
    pub consts: HashMap<String, Ty>,
    /// `Enum.Variant` and `Enum.Variant(...)` expressions: (enum, variant index).
    pub variant_refs: HashMap<NodeId, (String, usize)>,
    /// Expressions converted to another type by their context.
    pub coercions: HashMap<NodeId, Coercion>,
    /// `module.function(...)` calls into the standard library.
    pub module_calls: HashSet<NodeId>,
    /// Whether `main` returns `!`.
    pub main_fallible: bool,
    /// Type arguments of generic calls, struct literals and variant references.
    /// They may mention the type parameters of the enclosing declaration.
    pub inst_args: HashMap<NodeId, Vec<Ty>>,
    /// Closure literals.
    pub closures: HashMap<NodeId, ClosureInfo>,
    /// `module.f(...)` calls of a standard module written in Lu, with the function called.
    pub lu_module_calls: HashMap<NodeId, String>,
    /// Calls of the JSON built-ins, with the type they convert.
    pub json_calls: HashMap<NodeId, (JsonOp, Ty)>,
    /// The type of the error a `try` passes to its `catch`.
    pub catch_types: HashMap<NodeId, Ty>,
    /// The parameter mode each argument (and method receiver) is passed with.
    pub arg_modes: HashMap<NodeId, Mode>,
    /// The type of each local variable, by the offset of its declaration.
    pub local_types: HashMap<usize, Ty>,
    /// The type of each method receiver, by the offset of its declaration.
    pub receiver_types: HashMap<usize, Ty>,
    /// Names of top-level functions used as values.
    pub fn_refs: HashSet<NodeId>,
    /// Calls `f(...)` of a local variable holding a function value, with its type.
    pub fn_calls: HashMap<NodeId, Ty>,
    /// Calls `s.f(...)` of a struct field holding a function value.
    pub field_calls: HashSet<NodeId>,
}

#[derive(Debug, Clone)]
pub struct ClosureInfo {
    pub params: Vec<(String, Mode, Ty)>,
    pub ret: Ty,
    /// Variables of enclosing functions the closure uses, in order of first use.
    pub captures: Vec<(String, Ty)>,
    /// Captured variables the closure modifies (only when it does not escape).
    pub mutated: HashSet<String>,
    /// An escaping closure copies its captures; one that does not escape borrows them.
    pub escaping: bool,
    /// The body of a task (`spawn`): its captures are moved into it.
    pub task: bool,
    /// For each capture: whether the closure points to the variable (instead
    /// of holding its own copy).
    pub by_ref: Vec<bool>,
}

/// The built-ins that convert values to and from JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonOp {
    /// `to_json(value) -> str`
    Encode,
    /// `from_json[T](text) -> T!`
    Decode,
    /// `json_schema[T]() -> Json`
    Schema,
    /// `json(text) -> Json!`
    Parse,
    /// `ai__output_schema[T]() -> ?Json`: none for plain text.
    OutputSchema,
    /// `ai__output[T](text) -> T!`: the text itself for `str`.
    Output,
    /// `ai__check_schema[T]()`: only checks that `T` has a JSON form.
    CheckSchema,
}

impl JsonOp {
    fn from_name(name: &str) -> Option<JsonOp> {
        Some(match name {
            // `ai__...`: the same, for std/ai and generated code (never shadowed).
            "to_json" | "ai__to_json" => JsonOp::Encode,
            "from_json" | "ai__from_json" => JsonOp::Decode,
            "json_schema" | "ai__json_schema" => JsonOp::Schema,
            "json" | "ai__json" => JsonOp::Parse,
            "ai__output_schema" => JsonOp::OutputSchema,
            "ai__output" => JsonOp::Output,
            "ai__check_schema" => JsonOp::CheckSchema,
            _ => return None,
        })
    }
}

/// A closure being checked.
struct ClosureCtx {
    /// Scopes from this index on belong to the closure; older ones are captured.
    scope_base: usize,
    escaping: bool,
    captures: Vec<(String, Ty)>,
    mutated: HashSet<String>,
    /// For a task: the `scope` it was spawned in directly (by index in
    /// `Checker::task_scopes`), if any.
    task: Option<Option<usize>>,
}

/// A `scope` being checked, with what its tasks and its own code do with
/// the variables declared outside it.
struct ScopeFrame {
    /// Scopes from this index on are inside the `scope`.
    scope_index: usize,
    closure_depth: usize,
    loop_depth: usize,
    try_count: usize,
    reads: HashSet<String>,
    writes: HashSet<String>,
    tasks: Vec<TaskSite>,
}

struct TaskSite {
    reads: HashSet<String>,
    writes: HashSet<String>,
    in_loop: bool,
    span: Span,
}

impl ClosureCtx {
    /// Whether the closure borrows a variable declared in scope `index`.
    fn borrows(&self, index: usize, frames: &[ScopeFrame]) -> bool {
        match self.task {
            Some(Some(frame)) => index < frames[frame].scope_index,
            Some(None) => false,
            None => !self.escaping,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Coercion {
    /// A `T` used as a `?T` (the target type).
    Some(Ty),
    /// A `T` used as a `T!`: success.
    Ok(Ty),
    /// An `Error` used as a `T!`: failure.
    Err(Ty),
    /// A `T` used as a `?T!`: success with a present value.
    OkSome(Ty),
    /// A struct or enum used as an interface value (the target interface type).
    Dyn(Ty),
    /// A struct or enum used as a `?I`: a present interface value.
    DynSome(Ty),
    /// A struct or enum used as an `I!`: a successful interface value.
    DynOk(Ty),
    /// A struct or enum used as the error of a `T!I`: a failure holding an interface value.
    DynErr(Ty),
}

impl Coercion {
    pub fn target(&self) -> &Ty {
        match self {
            Coercion::Some(t)
            | Coercion::Ok(t)
            | Coercion::Err(t)
            | Coercion::OkSome(t)
            | Coercion::Dyn(t)
            | Coercion::DynSome(t)
            | Coercion::DynOk(t)
            | Coercion::DynErr(t) => t,
        }
    }

    /// The interface type a struct or enum is boxed into, if any.
    pub fn iface(&self) -> Option<&Ty> {
        match self {
            Coercion::Dyn(t) => Some(t),
            Coercion::DynSome(t) | Coercion::DynOk(t) => match t {
                Ty::Optional(i) | Ty::Result(i, _) => Some(i),
                _ => None,
            },
            Coercion::DynErr(t) => match t {
                Ty::Result(_, e) => Some(e),
                _ => None,
            },
            _ => None,
        }
    }
}

impl Info {
    /// Copy types are duplicated instead of moved: `int`, `bool`, `str` and
    /// `Error` (immutable), function values, plain enums, copy structs, and
    /// optionals and results of those. A type parameter is not one here.
    pub fn is_copy(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Int | Ty::Bool | Ty::Str | Ty::ErrorT | Ty::Json | Ty::Fn(..) | Ty::Unit | Ty::Never | Ty::Error => true,
            // Handles share their value; a task is waited for once.
            Ty::Handle(h, _) => *h != Handle::Task,
            Ty::Struct(name, args) => self.structs.get(name).is_some_and(|s| s.is_copy) && args.iter().all(|a| self.is_copy(a)),
            Ty::Enum(name, _) => self.enums.get(name).is_some_and(|e| e.is_plain()),
            Ty::Optional(inner) => self.is_copy(inner),
            Ty::Result(value, err) => self.is_copy(value) && self.is_copy(err),
            _ => false,
        }
    }

    /// The type of an expression before any coercion.
    pub fn ty(&self, expr: &Expr) -> &Ty {
        self.expr_types.get(&expr.id).unwrap_or(&Ty::Error)
    }

    /// The type of the C value generated for an expression (after coercion).
    pub fn final_ty(&self, expr: &Expr) -> &Ty {
        self.coercions.get(&expr.id).map(Coercion::target).unwrap_or_else(|| self.ty(expr))
    }

    pub fn is_enum(&self, name: &str) -> bool {
        self.enums.contains_key(name)
    }
}

const BUILTINS: [&str; 4] = ["print", "panic", "chr", "error"];

/// Names of built-in types, which cannot be used for type parameters.
fn is_builtin_type(name: &str) -> bool {
    matches!(name, "int" | "bool" | "str" | "Error" | "Json" | "map" | "chan" | "Task" | "Mutex" | "Shared" | "Atomic")
}

/// The standard library modules Lu0 provides.
const MODULES: [&str; 8] = ["std/fs", "std/os", "std/io", "std/time", "std/http", "std/ai", "std/ai/mock", "std/ui"];

/// Signatures of standard library functions: `fs.read_file`...
pub fn module_fn(module: &str, name: &str) -> Option<FnSig> {
    let sig = |params: Vec<(&str, Ty)>, ret: Ty| FnSig {
        type_params: Vec::new(),
        params: params.into_iter().map(|(n, t)| (n.to_string(), Mode::Read, t)).collect(),
        ret,
    };
    let str_list = || Ty::List(Box::new(Ty::Str));
    let fallible = Ty::fallible;
    Some(match (module, name) {
        ("fs", "read_file") => sig(vec![("path", Ty::Str)], fallible(Ty::Str)),
        ("fs", "write_file") => sig(vec![("path", Ty::Str), ("content", Ty::Str)], fallible(Ty::Unit)),
        ("fs", "exists") => sig(vec![("path", Ty::Str)], Ty::Bool),
        ("fs", "list_dir") => sig(vec![("path", Ty::Str)], fallible(str_list())),
        ("os", "args") => sig(vec![], str_list()),
        ("time", "sleep") => sig(vec![("ms", Ty::Int)], Ty::Unit),
        ("http", "get") => sig(vec![("url", Ty::Str), ("headers", str_list())], fallible(Ty::Str)),
        ("http", "post") => sig(vec![("url", Ty::Str), ("headers", str_list()), ("body", Ty::Str)], fallible(Ty::Str)),
        ("time", "now_ms") => sig(vec![], Ty::Int),
        ("sys", "listen" | "connect") => sig(vec![("addr", Ty::Str)], fallible(Ty::Int)),
        ("sys", "accept") => sig(vec![("socket", Ty::Int)], fallible(Ty::Int)),
        ("sys", "write") => sig(vec![("socket", Ty::Int), ("data", Ty::Str)], fallible(Ty::Unit)),
        ("sys", "read_until") => sig(vec![("socket", Ty::Int), ("end", Ty::Str), ("max", Ty::Int)], fallible(Ty::Str)),
        ("sys", "read_n") => sig(vec![("socket", Ty::Int), ("n", Ty::Int)], fallible(Ty::Str)),
        ("sys", "close" | "shutdown") => sig(vec![("socket", Ty::Int)], Ty::Unit),
        ("sys", "timeout") => sig(vec![("socket", Ty::Int), ("ms", Ty::Int)], Ty::Unit),
        ("sys", "lower") => sig(vec![("text", Ty::Str)], Ty::Str),
        ("sys", "script") => sig(vec![], Ty::Str),
        ("sys", "utf8_valid") => sig(vec![("text", Ty::Str)], Ty::Bool),
        ("sys", "percent_decode") => sig(vec![("text", Ty::Str)], Ty::Str),
        ("sys", "ws_accept_key") => sig(vec![("key", Ty::Str)], Ty::Str),
        ("sys", "ws_new_key") => sig(vec![], Ty::Str),
        ("sys", "ws_send") => sig(vec![("socket", Ty::Int), ("text", Ty::Str), ("mask", Ty::Bool)], fallible(Ty::Unit)),
        ("sys", "ws_recv") => sig(vec![("socket", Ty::Int), ("mask", Ty::Bool)], fallible(Ty::Optional(Box::new(Ty::Str)))),
        ("sys", "ws_close") => sig(vec![("socket", Ty::Int), ("mask", Ty::Bool)], Ty::Unit),
        ("os", "env") => sig(vec![("name", Ty::Str)], Ty::Optional(Box::new(Ty::Str))),
        ("os", "exit") => sig(vec![("code", Ty::Int)], Ty::Never),
        ("os", "run") => sig(vec![("program", Ty::Str), ("args", str_list())], fallible(Ty::Int)),
        ("io", "read_line") => sig(vec![], Ty::Optional(Box::new(Ty::Str))),
        ("io", "write" | "eprint") => sig(vec![("text", Ty::Str)], Ty::Unit),
        _ => return None,
    })
}

/// Methods every list, string and optional has, plus `clone` on every type.
pub fn builtin_method(recv: &Ty, name: &str) -> Option<MethodSig> {
    let read = |params: Vec<(&str, Ty)>, ret: Ty| MethodSig {
        recv_mode: Mode::Read,
        sig: FnSig {
            type_params: Vec::new(),
            params: params.into_iter().map(|(n, t)| (n.to_string(), Mode::Read, t)).collect(),
            ret,
        },
    };
    // A task is waited for once, so its handle is not duplicated.
    if name == "clone" && recv.has_value() && !recv.is_error() && !matches!(recv, Ty::Handle(Handle::Task, _)) {
        return Some(read(vec![], recv.clone()));
    }
    match (recv, name) {
        (Ty::List(_) | Ty::Str, "len") => Some(read(vec![], Ty::Int)),
        (Ty::List(_) | Ty::Str, "is_empty") => Some(read(vec![], Ty::Bool)),
        (Ty::List(item), "push") => Some(MethodSig {
            recv_mode: Mode::Mut,
            sig: FnSig { type_params: Vec::new(), params: vec![("item".to_string(), Mode::Own, (**item).clone())], ret: Ty::Unit },
        }),
        (Ty::List(item), "pop") => Some(MethodSig {
            recv_mode: Mode::Mut,
            sig: FnSig { type_params: Vec::new(), params: vec![], ret: Ty::Optional(item.clone()) },
        }),
        (Ty::List(item), "join") if **item == Ty::Str => Some(read(vec![("separator", Ty::Str)], Ty::Str)),
        (Ty::Handle(Handle::Chan, _), "close") => Some(read(vec![], Ty::Unit)),
        (Ty::Handle(Handle::Task, result), "wait") => Some(MethodSig {
            recv_mode: Mode::Own,
            sig: FnSig { type_params: Vec::new(), params: vec![], ret: (**result).clone() },
        }),
        (Ty::Handle(Handle::Mutex | Handle::Shared, value), "get") => Some(read(vec![], (**value).clone())),
        (Ty::Handle(Handle::Mutex, value), "set") => Some(MethodSig {
            recv_mode: Mode::Read,
            sig: FnSig { type_params: Vec::new(), params: vec![("value".to_string(), Mode::Own, (**value).clone())], ret: Ty::Unit },
        }),
        (Ty::Handle(Handle::Atomic, _), "get") => Some(read(vec![], Ty::Int)),
        (Ty::Handle(Handle::Atomic, _), "set") => Some(read(vec![("value", Ty::Int)], Ty::Unit)),
        (Ty::Handle(Handle::Atomic, _), "add") => Some(read(vec![("n", Ty::Int)], Ty::Int)),
        (Ty::List(item), "filter" | "find" | "any" | "all") => {
            let pred = Ty::Fn(vec![(Mode::Read, (**item).clone())], Box::new(Ty::Bool));
            let ret = match name {
                "filter" => recv.clone(),
                "find" => Ty::Optional(item.clone()),
                _ => Ty::Bool,
            };
            Some(read(vec![("f", pred)], ret))
        }
        (Ty::Str, "byte") => Some(read(vec![("index", Ty::Int)], Ty::Int)),
        (Ty::Str, "slice") => Some(read(vec![("start", Ty::Int), ("end", Ty::Int)], Ty::Str)),
        (Ty::Str, "contains" | "starts_with" | "ends_with") => Some(read(vec![("text", Ty::Str)], Ty::Bool)),
        (Ty::Str, "find") => Some(read(vec![("text", Ty::Str)], Ty::Optional(Box::new(Ty::Int)))),
        (Ty::Str, "split") => Some(read(vec![("separator", Ty::Str)], Ty::List(Box::new(Ty::Str)))),
        (Ty::Str, "trim") => Some(read(vec![], Ty::Str)),
        (Ty::Str, "repeat") => Some(read(vec![("count", Ty::Int)], Ty::Str)),
        (Ty::Str, "parse_int") => Some(read(vec![], Ty::Optional(Box::new(Ty::Int)))),
        (Ty::Optional(_), "is_some" | "is_none") => Some(read(vec![], Ty::Bool)),
        (Ty::ErrorT, "message") => Some(read(vec![], Ty::Str)),
        (Ty::Json, "text") => Some(read(vec![], Ty::Str)),
        (Ty::Map(..), "len") => Some(read(vec![], Ty::Int)),
        (Ty::Map(..), "is_empty") => Some(read(vec![], Ty::Bool)),
        (Ty::Map(k, v), "get") => Some(read(vec![("key", (**k).clone())], Ty::Optional(v.clone()))),
        (Ty::Map(k, _), "has") => Some(read(vec![("key", (**k).clone())], Ty::Bool)),
        (Ty::Map(k, _), "keys") => Some(read(vec![], Ty::List(k.clone()))),
        (Ty::Map(_, v), "values") => Some(read(vec![], Ty::List(v.clone()))),
        (Ty::Map(k, v), "set") => Some(MethodSig {
            recv_mode: Mode::Mut,
            sig: FnSig {
                type_params: Vec::new(),
                params: vec![("key".to_string(), Mode::Own, (**k).clone()), ("value".to_string(), Mode::Own, (**v).clone())],
                ret: Ty::Unit,
            },
        }),
        (Ty::Map(k, v), "remove") => Some(MethodSig {
            recv_mode: Mode::Mut,
            sig: FnSig { type_params: Vec::new(), params: vec![("key".to_string(), Mode::Read, (**k).clone())], ret: Ty::Optional(v.clone()) },
        }),
        _ => None,
    }
}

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

    /// A function-typed parameter: a borrow of a closure that may live on the
    /// caller's stack, so it must not be stored.
    fn is_borrowed_fn(&self) -> bool {
        matches!(self.kind, LocalKind::Param(Mode::Read)) && matches!(self.ty, Ty::Fn(..))
    }
}

struct Checker {
    info: Info,
    diags: Vec<Diag>,
    scopes: Vec<HashMap<String, Local>>,
    ret: Ty,
    loop_depth: usize,
    in_loop_header: bool,
    /// Places borrowed by enclosing `for x in place` loops, with the index of the
    /// scope that declares the root variable (so shadowing names do not count).
    iter_borrows: Vec<(Vec<String>, Option<usize>)>,
    /// Short names of imported modules (`fs` for `import "std/fs"`).
    imports: HashSet<String>,
    /// Number of enclosing `try` blocks: inside one, `?` jumps to `catch`.
    try_depth: usize,
    /// Type parameters in scope (of the declaration being checked) and their bounds.
    type_params: Vec<(String, Vec<Ty>)>,
    /// Solutions of inference variables.
    vars: HashMap<u32, Ty>,
    next_var: u32,
    /// Allows compiler-generated names containing `__` (expanded programs).
    allow_reserved: bool,
    /// Closures being checked, outermost first.
    closures: Vec<ClosureCtx>,
    /// Closure literals passed directly to a function-typed parameter.
    nonescaping: HashSet<NodeId>,
    /// Borrowed functions passed directly to a function-typed parameter.
    fn_borrow_ok: HashSet<NodeId>,
    /// In an expanded program: what the generic program decided.
    hints: ExpansionHints,
    /// For each enclosing `try`: the error types of its `?`s.
    try_errors: Vec<Vec<(Ty, Span)>>,
    /// Enclosing `scope` blocks, outermost first.
    task_scopes: Vec<ScopeFrame>,
    /// Where the standard library written in Lu starts (see `Program::std_from`).
    std_from: usize,
    std_files: Vec<(usize, String)>,
}

/// Decisions of the generic program that its expansion keeps, by the id of
/// the same expression in the expansion, even where the expansion's own
/// types would allow another choice: how each expression is converted (a
/// `T` that becomes the error type `E` of a `T!E` still succeeds), and the
/// error type each `catch` receives (two error types that become the same
/// one still arrive as `Error`).
#[derive(Debug, Default, Clone)]
pub struct ExpansionHints {
    pub coercions: HashMap<NodeId, fn(Ty) -> Coercion>,
    pub catch_types: HashMap<NodeId, Ty>,
}

impl Coercion {
    /// The constructor of this kind of conversion.
    pub fn kind(&self) -> fn(Ty) -> Coercion {
        match self {
            Coercion::Some(_) => Coercion::Some,
            Coercion::Ok(_) => Coercion::Ok,
            Coercion::Err(_) => Coercion::Err,
            Coercion::OkSome(_) => Coercion::OkSome,
            Coercion::Dyn(_) => Coercion::Dyn,
            Coercion::DynSome(_) => Coercion::DynSome,
            Coercion::DynOk(_) => Coercion::DynOk,
            Coercion::DynErr(_) => Coercion::DynErr,
        }
    }
}

/// Checks a program as written, generic declarations included.
pub fn check(program: &Program) -> Result<Info, Vec<Diag>> {
    check_with(program, false, &ExpansionHints::default())
}

/// Checks a program produced by the generic expansion (`mono`), whose names
/// may contain `__`.
pub fn check_expanded(program: &Program, hints: &ExpansionHints) -> Result<Info, Vec<Diag>> {
    check_with(program, true, hints)
}

fn check_with(program: &Program, allow_reserved: bool, hints: &ExpansionHints) -> Result<Info, Vec<Diag>> {
    let mut checker = Checker {
        info: Info::default(),
        diags: Vec::new(),
        scopes: Vec::new(),
        ret: Ty::Unit,
        loop_depth: 0,
        in_loop_header: false,
        iter_borrows: Vec::new(),
        imports: HashSet::new(),
        try_depth: 0,
        type_params: Vec::new(),
        vars: HashMap::new(),
        next_var: 0,
        allow_reserved,
        closures: Vec::new(),
        nonescaping: HashSet::new(),
        fn_borrow_ok: HashSet::new(),
        hints: hints.clone(),
        try_errors: Vec::new(),
        task_scopes: Vec::new(),
        std_from: program.std_from,
        std_files: program.std_files.clone(),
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
        // Generated declarations repeat what they come from (the type of a tool parameter).
        checker.diags.dedup_by(|a, b| a.span == b.span && a.message == b.message);
        Err(checker.diags)
    }
}

/// The expected type with `?` and `!` layers removed: a `Stack[int]` is what
/// a `?Stack[int]` or `Stack[int]!` context ends up holding.
fn peel(expected: Option<&Ty>) -> Option<&Ty> {
    let mut ty = expected?;
    while let Ty::Optional(inner) | Ty::Result(inner, _) = ty {
        ty = inner;
    }
    Some(ty)
}

/// Every type a value may end up as in a context: the context itself, and
/// what its `?` and `!` layers hold, the success before the error
/// (`Box[int]!Res[str]` gives `Box[int]` and `Res[str]`).
fn layers(expected: Option<&Ty>) -> Vec<&Ty> {
    fn walk<'t>(ty: &'t Ty, out: &mut Vec<&'t Ty>) {
        out.push(ty);
        match ty {
            Ty::Optional(inner) => walk(inner, out),
            Ty::Result(value, err) => {
                walk(value, out);
                walk(err, out);
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Some(ty) = expected {
        walk(ty, &mut out);
    }
    out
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
            } else if !checker.allow_reserved && name.contains("__") && span.start < checker.std_from {
                checker.error(Diag::new(format!("`{name}`: identifiers containing `__` are reserved for the compiler"), span));
            } else if matches!(name, "Error" | "Json" | "Task" | "Mutex" | "Shared" | "Atomic") {
                checker.error(Diag::new(format!("`{name}` is a built-in type and cannot be redefined"), span));
            } else if is_builtin_bound(name) {
                checker.error(Diag::new(format!("`{name}` is a built-in bound and cannot be redefined"), span));
            } else if let Some(&first) = names.get(name) {
                if span.start >= checker.std_from && first.start < checker.std_from {
                    let module = checker.std_files.iter().rev().find(|(base, _)| *base <= span.start).map_or("std", |(_, m)| m.as_str());
                    checker.error(Diag::new(format!("`{name}` is a name of `{module}`, which this program uses"), first)
                        .with_help("choose another name for it"));
                } else {
                    checker.error(Diag::new(format!("`{name}` is declared more than once"), span));
                }
            } else {
                names.insert(name.to_string(), span);
            }
        };

        // Type names first, so any field or parameter can refer to any type.
        for item in &program.items {
            match item {
                Item::Struct(s) => {
                    declare(self, &s.name, s.name_span);
                    let params = s.type_params.iter().map(|p| p.name.clone()).collect();
                    let field_docs = s.fields.iter().map(|f| f.doc.clone()).collect();
                    self.info.structs.insert(
                        s.name.clone(),
                        StructInfo { params, fields: Vec::new(), is_copy: s.is_copy, doc: s.doc.clone(), field_docs },
                    );
                }
                Item::Enum(e) => {
                    declare(self, &e.name, e.name_span);
                    let params = e.type_params.iter().map(|p| p.name.clone()).collect();
                    self.info.enums.insert(e.name.clone(), EnumInfo { params, variants: Vec::new() });
                }
                Item::Interface(i) => {
                    declare(self, &i.name, i.name_span);
                    let params = i.type_params.iter().map(|p| p.name.clone()).collect();
                    self.info.interfaces.insert(i.name.clone(), InterfaceInfo { params, methods: Vec::new() });
                }
                _ => {}
            }
        }
        for item in &program.items {
            match item {
                Item::Struct(s) => self.collect_struct(s),
                Item::Enum(e) => self.collect_enum(e),
                Item::Interface(i) => self.collect_interface(i),
                Item::Fn(f) if f.receiver.is_some() => self.collect_method(f),
                Item::Fn(f) => {
                    declare(self, &f.name, f.name_span);
                    let sig = self.fn_sig(f);
                    self.info.fns.insert(f.name.clone(), sig);
                }
                Item::Const(c) => declare(self, &c.name, c.name_span),
                Item::Import { path, span } => {
                    // `std/sys`: the primitives under the standard library written in Lu.
                    let std_only = path == "std/sys" && span.start >= self.std_from;
                    if MODULES.contains(&path.as_str()) || std_only {
                        let short = path.rsplit('/').next().unwrap().to_string();
                        // Imports apply to the whole module, so several files may import the same module.
                        self.imports.insert(short);
                    } else {
                        self.error(Diag::new(format!("unknown module `{path}`"), *span)
                            .with_help("Lu0 provides `std/fs`, `std/os`, `std/io`, `std/time`, `std/http`, `std/ai`, `std/ai/mock` and `std/ui`"));
                    }
                }
            }
        }
        self.check_copy_structs(program);
        self.order_types(program);

        // The entry points: `main`, and `browser` for the part that runs in the browser.
        let mut entries = 0;
        for entry in ["main", "browser"] {
            let Some(f) = program.items.iter().find_map(|i| match i {
                Item::Fn(f) if f.name == entry && f.receiver.is_none() => Some(f),
                _ => None,
            }) else {
                continue;
            };
            entries += 1;
            if let Some(p) = f.type_params.first() {
                self.error(Diag::new(format!("`{entry}` cannot have type parameters"), p.span));
            }
            let fallible = f.ret.as_ref().is_some_and(|r| self.peek_type(r) == Ty::fallible(Ty::Unit));
            if !f.params.is_empty() || (f.ret.is_some() && !fallible) {
                self.error(Diag::new(format!("`{entry}` must take no parameters and return nothing or `!`"), f.name_span)
                    .with_help(format!("write `fn {entry}()` or `fn {entry}() -> !`")));
            }
            if entry == "main" {
                self.info.main_fallible = fallible;
            }
        }
        if entries == 0 {
            self.error(Diag::new("the program has no `main` function", Span::new(0, 0))
                .with_help("add `fn main() { }` (or `fn browser() { }` for a program that only runs in the browser)"));
        }
    }

    fn resolve_type(&mut self, ty: &TypeExpr) -> Ty {
        match &ty.kind {
            TypeKind::List(inner) => Ty::List(Box::new(self.resolve_type(inner))),
            TypeKind::Optional(inner) => Ty::Optional(Box::new(self.resolve_type(inner))),
            TypeKind::Result(value, err) => {
                let value_ty = value.as_ref().map_or(Ty::Unit, |v| self.resolve_type(v));
                let err_ty = err.as_ref().map_or(Ty::ErrorT, |e| self.resolve_type(e));
                if matches!(value_ty, Ty::Result(..)) {
                    self.error(Diag::new("a fallible type cannot be fallible again", ty.span));
                } else if matches!(err_ty, Ty::Result(..)) {
                    self.error(Diag::new(format!("`{err_ty}` cannot be an error type"), err.as_ref().unwrap().span)
                        .with_help("use a struct or an enum for errors"));
                } else if value_ty == err_ty && !value_ty.is_error() && !self.allow_reserved {
                    // `return x` could not tell success from failure.
                    self.error(Diag::new(format!("`{ty_text}` uses the same type for the value and the error", ty_text = Ty::Result(Box::new(value_ty.clone()), Box::new(err_ty.clone()))), ty.span)
                        .with_help("wrap one of them in a struct, or use an enum for the error"));
                }
                Ty::Result(Box::new(value_ty), Box::new(err_ty))
            }
            TypeKind::Map(key, value) => {
                let key_ty = self.resolve_type(key);
                if !self.satisfies(&key_ty, "Hash") {
                    self.error(Diag::new(format!("map keys must be `int` or `str`, found `{key_ty}`"), key.span));
                }
                Ty::Map(Box::new(key_ty), Box::new(self.resolve_type(value)))
            }
            TypeKind::Fn(params, ret) => {
                let params = params.iter().map(|(m, t)| (*m, self.resolve_type(t))).collect();
                let ret = ret.as_ref().map_or(Ty::Unit, |r| self.resolve_type(r));
                Ty::Fn(params, Box::new(ret))
            }
            TypeKind::App(name, args) if Handle::from_name(name).is_some() => {
                let handle = Handle::from_name(name).unwrap();
                let args: Vec<Ty> = args.iter().map(|a| self.resolve_type(a)).collect();
                match args.as_slice() {
                    [Ty::Int] | [Ty::Error] if handle == Handle::Atomic => Ty::Handle(handle, Box::new(args[0].clone())),
                    [_] if handle == Handle::Atomic => {
                        self.error(Diag::new("`Atomic` only holds an `int`: `Atomic[int]`", ty.span));
                        Ty::Error
                    }
                    [arg] => Ty::Handle(handle, Box::new(arg.clone())),
                    _ => {
                        self.error(Diag::new(format!("`{name}` takes one type argument"), ty.span));
                        Ty::Error
                    }
                }
            }
            TypeKind::App(name, args) => {
                let args: Vec<Ty> = args.iter().map(|a| self.resolve_type(a)).collect();
                let params = self.decl_params(name);
                match params {
                    None if is_builtin_type(name) || self.is_type_param(name) => {
                        self.error(Diag::new(format!("`{name}` does not take type arguments"), ty.span));
                        Ty::Error
                    }
                    None => {
                        self.error(Diag::new(format!("unknown type `{name}`"), ty.span));
                        Ty::Error
                    }
                    Some(params) if params.is_empty() => {
                        self.error(Diag::new(format!("`{name}` is not generic"), ty.span)
                            .with_help(format!("write `{name}` without type arguments")));
                        Ty::Error
                    }
                    Some(params) if params.len() != args.len() => {
                        self.error(Diag::new(
                            format!("`{name}` takes {} type argument{}, but {} were given", params.len(),
                                if params.len() == 1 { "" } else { "s" }, args.len()),
                            ty.span,
                        ));
                        Ty::Error
                    }
                    Some(_) => self.named_type(name, args),
                }
            }
            TypeKind::Named(name) => match name.as_str() {
                "Error" => Ty::ErrorT,
                "int" => Ty::Int,
                "bool" => Ty::Bool,
                "str" => Ty::Str,
                "Json" => Ty::Json,
                // A task that returns nothing.
                "Task" => Ty::Handle(Handle::Task, Box::new(Ty::Unit)),
                "Mutex" | "Shared" | "Atomic" | "chan" => {
                    self.error(Diag::new(format!("`{name}` needs a type argument: `{name}[T]`"), ty.span));
                    Ty::Error
                }
                "uint" | "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "byte" | "f32" | "f64"
                | "rune" | "Duration" => {
                    self.error(
                        Diag::new(format!("type `{name}` is not supported in Lu0 yet"), ty.span)
                            .with_help("Lu0 supports `int`, `bool`, `str`, lists, optionals, maps, structs and enums"),
                    );
                    Ty::Error
                }
                name if self.is_type_param(name) => Ty::Param(name.to_string()),
                name => match self.decl_params(name) {
                    Some(params) if !params.is_empty() => {
                        let blanks = vec!["T"; params.len()].join(", ");
                        self.error(Diag::new(format!("`{name}` is generic and needs type arguments"), ty.span)
                            .with_help(format!("write `{name}[{blanks}]` with the types you need")));
                        Ty::Error
                    }
                    Some(_) => self.named_type(name, Vec::new()),
                    None => {
                        self.error(Diag::new(format!("unknown type `{name}`"), ty.span));
                        Ty::Error
                    }
                },
            },
        }
    }

    /// Resolves a type that was already validated during collection.
    fn peek_type(&self, ty: &TypeExpr) -> Ty {
        match &ty.kind {
            TypeKind::List(inner) => Ty::List(Box::new(self.peek_type(inner))),
            TypeKind::Optional(inner) => Ty::Optional(Box::new(self.peek_type(inner))),
            TypeKind::Result(value, err) => Ty::Result(
                Box::new(value.as_ref().map_or(Ty::Unit, |v| self.peek_type(v))),
                Box::new(err.as_ref().map_or(Ty::ErrorT, |e| self.peek_type(e))),
            ),
            TypeKind::Map(key, value) => Ty::Map(Box::new(self.peek_type(key)), Box::new(self.peek_type(value))),
            TypeKind::Fn(params, ret) => Ty::Fn(
                params.iter().map(|(m, t)| (*m, self.peek_type(t))).collect(),
                Box::new(ret.as_ref().map_or(Ty::Unit, |r| self.peek_type(r))),
            ),
            TypeKind::App(name, args) if Handle::from_name(name).is_some() && args.len() == 1 => {
                Ty::Handle(Handle::from_name(name).unwrap(), Box::new(self.peek_type(&args[0])))
            }
            TypeKind::App(name, args) => {
                let args: Vec<Ty> = args.iter().map(|a| self.peek_type(a)).collect();
                if self.decl_params(name).is_some_and(|p| p.len() == args.len()) {
                    self.named_type(name, args)
                } else {
                    Ty::Error
                }
            }
            TypeKind::Named(name) => match name.as_str() {
                "Error" => Ty::ErrorT,
                "int" => Ty::Int,
                "bool" => Ty::Bool,
                "str" => Ty::Str,
                "Task" => Ty::Handle(Handle::Task, Box::new(Ty::Unit)),
                "Json" => Ty::Json,
                name if self.is_type_param(name) => Ty::Param(name.to_string()),
                name if self.decl_params(name).is_some_and(|p| p.is_empty()) => self.named_type(name, Vec::new()),
                _ => Ty::Error,
            },
        }
    }

    /// The type parameters of a struct, enum or interface, or `None` if `name`
    /// is none of them.
    fn decl_params(&self, name: &str) -> Option<Vec<String>> {
        if let Some(s) = self.info.structs.get(name) {
            return Some(s.params.clone());
        }
        if let Some(i) = self.info.interfaces.get(name) {
            return Some(i.params.clone());
        }
        self.info.enums.get(name).map(|e| e.params.clone())
    }

    fn named_type(&self, name: &str, args: Vec<Ty>) -> Ty {
        if self.info.enums.contains_key(name) {
            Ty::Enum(name.to_string(), args)
        } else if self.info.interfaces.contains_key(name) {
            Ty::Iface(name.to_string(), args)
        } else {
            Ty::Struct(name.to_string(), args)
        }
    }

    fn is_type_param(&self, name: &str) -> bool {
        self.type_params.iter().any(|(n, _)| n == name)
    }

    fn param_bounds(&self, name: &str) -> Vec<Ty> {
        self.type_params.iter().find(|(n, _)| n == name).map(|(_, b)| b.clone()).unwrap_or_default()
    }

    /// Whether `ty` meets a built-in bound (see the table in SPEC §7, "Generics").
    fn satisfies(&self, ty: &Ty, bound: &str) -> bool {
        let param_has = |name: &str, accepted: &[&str]| {
            self.param_bounds(name).iter().any(|b| matches!(b, Ty::Iface(n, _) if accepted.contains(&n.as_str())))
        };
        match (bound, ty) {
            (_, Ty::Error) | ("Clone", _) => true,
            ("Eq", Ty::Int | Ty::Bool | Ty::Str) => true,
            ("Eq", Ty::Enum(name, _)) => self.info.enums.get(name).is_some_and(|e| e.is_plain()),
            ("Eq", Ty::Param(p)) => param_has(p, &["Eq", "Ordered", "Hash"]),
            ("Ordered", Ty::Int) => true,
            ("Ordered", Ty::Param(p)) => param_has(p, &["Ordered"]),
            ("Hash", Ty::Int | Ty::Str) => true,
            ("Hash", Ty::Param(p)) => param_has(p, &["Hash"]),
            _ => false,
        }
    }

    /// Whether `ty` meets a bound: a built-in one, or an interface. On failure,
    /// the reason, for the error message.
    fn meets(&self, ty: &Ty, bound: &Ty) -> Result<(), String> {
        let Ty::Iface(name, args) = bound else { return Ok(()) };
        if is_builtin_bound(name) {
            return if self.satisfies(ty, name) { Ok(()) } else { Err(String::new()) };
        }
        // Only what can become an interface value meets an interface, so a
        // generic body that converts a `T` to one is valid in every expansion.
        match ty {
            _ if ty.has_error() || bound.has_error() => Ok(()),
            Ty::Param(p) if self.param_bounds(p).contains(bound) => Ok(()),
            Ty::Param(p) => Err(format!("`{bound}` is not among the bounds of `{p}`")),
            Ty::Iface(..) if ty == bound => Ok(()),
            Ty::Iface(..) => Err("an interface value only meets its own interface".to_string()),
            Ty::Struct(type_name, _) | Ty::Enum(type_name, _) => {
                let iface = &self.info.interfaces[name];
                let map = param_map(&iface.params, args);
                for (method, wanted) in &iface.methods {
                    let wanted = instantiate_sig(wanted, &map);
                    let Some(found) = self.info.methods.get(&(type_name.clone(), method.clone())) else {
                        return Err(format!("it has no method `{method}`"));
                    };
                    // Callers pass closures that do not escape where the interface
                    // takes a function; the method must not keep them.
                    let (iface_borrows, own_borrows) = (fn_borrows(&iface.methods_sig(method).sig.params), fn_borrows(&found.sig.params));
                    if let Some(i) = (0..iface_borrows.len()).find(|&i| iface_borrows[i] && !own_borrows.get(i).copied().unwrap_or(false)) {
                        return Err(format!(
                            "its method `{method}` declares parameter {} with a type parameter where `{name}` takes a function; declare it with the function type",
                            i + 1
                        ));
                    }
                    let found = instantiate_method(found.clone(), ty);
                    if !same_sig(&found, &wanted) {
                        return Err(format!(
                            "its method `{}` does not match `{}`",
                            show_sig(method, &found),
                            show_sig(method, &wanted)
                        ));
                    }
                }
                Ok(())
            }
            _ => Err("only structs and enums meet interfaces".to_string()),
        }
    }

    /// The signature of `ty.method(...)`: a user method, a built-in one, or
    /// one from an interface (the type of an interface value, or a bound of a
    /// type parameter).
    fn method_sig(&self, ty: &Ty, method: &str) -> Option<MethodSig> {
        match ty {
            Ty::Struct(name, _) | Ty::Enum(name, _) => {
                if let Some(m) = self.info.methods.get(&(name.clone(), method.to_string())) {
                    return Some(instantiate_method(m.clone(), ty));
                }
            }
            Ty::Iface(name, args) => {
                if let Some(m) = self.iface_method(name, args, method) {
                    return Some(m);
                }
            }
            Ty::Param(p) => {
                for bound in self.param_bounds(p) {
                    if let Ty::Iface(name, args) = &bound {
                        if let Some(m) = self.iface_method(name, args, method) {
                            return Some(m);
                        }
                    }
                }
            }
            _ => {}
        }
        builtin_method(ty, method)
    }

    fn iface_method(&self, name: &str, args: &[Ty], method: &str) -> Option<MethodSig> {
        let iface = self.info.interfaces.get(name)?;
        let (_, sig) = iface.methods.iter().find(|(m, _)| m == method)?;
        Some(instantiate_sig(sig, &param_map(&iface.params, args)))
    }

    /// Resolves a bound: a built-in one (`Eq`, `Ordered`, `Hash`, `Clone`) or
    /// an interface, possibly generic (`Repository[T]`).
    fn resolve_bound(&mut self, bound: &TypeExpr) -> Ty {
        if let TypeKind::Named(name) | TypeKind::App(name, _) = &bound.kind {
            if is_builtin_bound(name) {
                return Ty::Iface(name.clone(), Vec::new());
            }
            if self.decl_params(name).is_none() && !is_builtin_type(name) && !self.is_type_param(name) {
                self.error(Diag::new(format!("unknown bound `{name}`"), bound.span)
                    .with_help("a bound is an interface or one of `Eq`, `Ordered`, `Hash` and `Clone`"));
                return Ty::Error;
            }
        }
        match self.resolve_type(bound) {
            ty @ Ty::Iface(..) => ty,
            ty if ty.has_error() => Ty::Error,
            other => {
                self.error(Diag::new(format!("`{other}` is not an interface, so it cannot be a bound"), bound.span)
                    .with_help("a bound is an interface or one of `Eq`, `Ordered`, `Hash` and `Clone`"));
                Ty::Error
            }
        }
    }

    /// Validates the type parameters of a declaration and puts them in scope.
    /// Returns the previous scope, to restore with `self.type_params = saved`.
    fn enter_type_params(&mut self, params: &[TypeParam], bounds_allowed: bool) -> Vec<(String, Vec<Ty>)> {
        let mut scope: Vec<(String, Vec<Ty>)> = Vec::new();
        for p in params {
            if scope.iter().any(|(n, _)| n == &p.name) {
                self.error(Diag::new(format!("type parameter `{}` is declared more than once", p.name), p.span));
                continue;
            }
            if is_builtin_type(&p.name) || self.decl_params(&p.name).is_some() {
                self.error(Diag::new(format!("type parameter `{}` has the name of an existing type", p.name), p.span));
            }
            if !self.allow_reserved && p.name.contains("__") && p.span.start < self.std_from {
                self.error(Diag::new(format!("`{}`: identifiers containing `__` are reserved for the compiler", p.name), p.span));
            }
            if !p.bounds.is_empty() && !bounds_allowed {
                self.error(Diag::new("bounds are only allowed on the type parameters of functions", p.span)
                    .with_help(format!("write `{}` here, and the bound on the functions that need it", p.name)));
            }
            scope.push((p.name.clone(), Vec::new()));
        }
        // Bounds are resolved with every parameter in scope: `[T, R: Repository[T]]`.
        let saved = std::mem::replace(&mut self.type_params, scope);
        if bounds_allowed {
            for p in params {
                let bounds: Vec<Ty> = p.bounds.iter().map(|b| self.resolve_bound(b)).collect();
                self.check_bound_conflicts(p, &bounds);
                if let Some(entry) = self.type_params.iter_mut().find(|(n, _)| n == &p.name) {
                    entry.1 = bounds;
                }
            }
        }
        saved
    }

    /// `T: A + B` where `A` and `B` declare the same method differently: no
    /// type could meet both.
    fn check_bound_conflicts(&mut self, param: &TypeParam, bounds: &[Ty]) {
        let mut seen: Vec<(String, MethodSig, &Ty)> = Vec::new();
        for bound in bounds {
            let Ty::Iface(name, args) = bound else { continue };
            let Some(iface) = self.info.interfaces.get(name) else { continue };
            for (method, _) in &iface.methods {
                let sig = self.iface_method(name, args, method).unwrap();
                match seen.iter().find(|(m, ..)| m == method) {
                    Some((_, other, other_bound)) if !same_sig(other, &sig) => {
                        let message = format!(
                            "the bounds of `{}` disagree on `{method}`: `{other_bound}` has `{}`, `{bound}` has `{}`",
                            param.name,
                            show_sig(method, other),
                            show_sig(method, &sig)
                        );
                        self.error(Diag::new(message, param.span));
                        return;
                    }
                    Some(_) => {}
                    None => seen.push((method.clone(), sig, bound)),
                }
            }
        }
    }

    // --------------------------------------------------------- inference

    fn fresh_var(&mut self) -> Ty {
        self.next_var += 1;
        Ty::Var(self.next_var)
    }

    /// `ty` with every solved inference variable replaced by its solution.
    fn resolve_vars(&self, ty: &Ty) -> Ty {
        match ty {
            Ty::Var(v) => match self.vars.get(v) {
                Some(t) => self.resolve_vars(t),
                None => ty.clone(),
            },
            Ty::Struct(n, a) => Ty::Struct(n.clone(), a.iter().map(|t| self.resolve_vars(t)).collect()),
            Ty::Enum(n, a) => Ty::Enum(n.clone(), a.iter().map(|t| self.resolve_vars(t)).collect()),
            Ty::Iface(n, a) => Ty::Iface(n.clone(), a.iter().map(|t| self.resolve_vars(t)).collect()),
            Ty::List(t) => Ty::List(Box::new(self.resolve_vars(t))),
            Ty::Optional(t) => Ty::Optional(Box::new(self.resolve_vars(t))),
            Ty::Result(t, e) => Ty::Result(Box::new(self.resolve_vars(t)), Box::new(self.resolve_vars(e))),
            Ty::Handle(h, t) => Ty::Handle(*h, Box::new(self.resolve_vars(t))),
            Ty::Map(k, v) => Ty::Map(Box::new(self.resolve_vars(k)), Box::new(self.resolve_vars(v))),
            Ty::Fn(ps, r) => Ty::Fn(ps.iter().map(|(m, t)| (*m, self.resolve_vars(t))).collect(), Box::new(self.resolve_vars(r))),
            other => other.clone(),
        }
    }

    /// Makes `a` and `b` equal by solving inference variables; false if they cannot be.
    fn unify_types(&mut self, a: &Ty, b: &Ty) -> bool {
        let (a, b) = (self.resolve_vars(a), self.resolve_vars(b));
        match (&a, &b) {
            (Ty::Var(x), Ty::Var(y)) if x == y => true,
            (Ty::Var(x), t) | (t, Ty::Var(x)) => {
                self.vars.insert(*x, t.clone());
                true
            }
            (Ty::Error, _) | (_, Ty::Error) => true,
            (Ty::List(p), Ty::List(q)) | (Ty::Optional(p), Ty::Optional(q)) => self.unify_types(p, q),
            (Ty::Result(p, e1), Ty::Result(q, e2)) => self.unify_types(p, q) && self.unify_types(e1, e2),
            (Ty::Handle(h1, p), Ty::Handle(h2, q)) => h1 == h2 && self.unify_types(p, q),
            (Ty::Map(k1, v1), Ty::Map(k2, v2)) => self.unify_types(k1, k2) && self.unify_types(v1, v2),
            (Ty::Fn(p1, r1), Ty::Fn(p2, r2)) => {
                p1.len() == p2.len()
                    && p1.iter().zip(p2).all(|((m1, t1), (m2, t2))| m1 == m2 && self.unify_types(t1, t2))
                    && self.unify_types(r1, r2)
            }
            (Ty::Struct(n1, a1), Ty::Struct(n2, a2)) | (Ty::Enum(n1, a1), Ty::Enum(n2, a2)) | (Ty::Iface(n1, a1), Ty::Iface(n2, a2)) => {
                n1 == n2 && a1.len() == a2.len() && a1.clone().iter().zip(a2.clone().iter()).all(|(x, y)| self.unify_types(x, y))
            }
            _ => a == b,
        }
    }

    /// The type arguments for a use of a generic declaration: the explicit
    /// ones, or a fresh inference variable per parameter.
    fn start_inst(&mut self, what: &str, params: &[String], explicit: &[TypeExpr], span: Span) -> Option<HashMap<String, Ty>> {
        if explicit.is_empty() {
            let vars: Vec<Ty> = params.iter().map(|_| self.fresh_var()).collect();
            return Some(param_map(params, &vars));
        }
        let args: Vec<Ty> = explicit.iter().map(|t| self.resolve_type(t)).collect();
        if args.len() != params.len() {
            self.error(Diag::new(
                format!("{what} takes {} type argument{}, but {} were given", params.len(),
                    if params.len() == 1 { "" } else { "s" }, args.len()),
                span,
            ));
            return None;
        }
        Some(param_map(params, &args))
    }

    /// Unifies the type a value is used as with the value's type, allowing
    /// the same conversions as `check_value`: a `T` used as a `?X` or an `X!`.
    fn unify_value(&mut self, wanted: &Ty, actual: &Ty) -> bool {
        if self.unify_types(wanted, actual) {
            return true;
        }
        let plain = !matches!(actual, Ty::Optional(_) | Ty::Result(..) | Ty::Never | Ty::Unit);
        match self.resolve_vars(wanted) {
            Ty::Optional(inner) | Ty::Result(inner, _) if plain => self.unify_types(&inner, actual),
            _ => false,
        }
    }

    /// Solves inference variables in `ty` from the expected type, directly or
    /// through its `?` and `!` layers.
    fn unify_expected(&mut self, ty: &Ty, expected: Option<&Ty>) {
        let Some(expected) = expected else { return };
        if !self.resolve_vars(ty).has_vars() {
            return;
        }
        // The first layer of the context that fits: `let x: ?int = max(1, 2)`
        // or `return empty()` in a `int!Box[int]` function.
        for layer in layers(Some(expected)) {
            let saved = self.vars.clone();
            if self.unify_types(ty, layer) {
                return;
            }
            self.vars = saved;
        }
    }

    /// Solves the type arguments of a use, checks their bounds, and records them.
    /// With `quiet`, an unsolved parameter is not reported (the context already has an error).
    fn finish_inst(&mut self, id: NodeId, what: &str, params: &[(String, Vec<Ty>)], mapping: &HashMap<String, Ty>, span: Span, quiet: bool) -> Vec<Ty> {
        let mut args = Vec::new();
        for (name, _) in params {
            let ty = self.resolve_vars(&mapping[name]);
            if ty.has_vars() {
                let names: Vec<&str> = params.iter().map(|(n, _)| n.as_str()).collect();
                if !quiet {
                    let plain = what.trim_matches('`');
                    self.error(Diag::new(format!("cannot infer the type parameter `{name}` of {what}"), span)
                        .with_help(format!("write the type arguments: `{plain}[{}]`", names.join(", "))));
                }
                args.push(Ty::Error);
                continue;
            }
            // Types that cannot stand for a type parameter.
            let invalid = match &ty {
                Ty::Unit | Ty::Never => Some(("this expression has no value, so it cannot be the type `{name}`", "")),
                Ty::Result(..) => Some((
                    "a fallible value (`T!`) cannot be the type `{name}`",
                    "handle the error first, with `?` or `or`",
                )),
                _ => None,
            };
            if let Some((message, help)) = invalid {
                if !quiet {
                    let mut diag = Diag::new(message.replace("{name}", name), span);
                    if !help.is_empty() {
                        diag = diag.with_help(help);
                    }
                    self.error(diag);
                }
                args.push(Ty::Error);
                continue;
            }
            args.push(ty);
        }
        // Bounds may mention the other parameters (`R: Repository[T]`): check
        // them with every argument known.
        let names: Vec<String> = params.iter().map(|(n, _)| n.clone()).collect();
        let solved = param_map(&names, &args);
        for ((name, bounds), ty) in params.iter().zip(&args) {
            for bound in bounds {
                let bound = bound.subst(&solved);
                if let Err(reason) = self.meets(ty, &bound) {
                    let mut message = format!("`{ty}` does not satisfy the bound `{bound}` of `{name}` in {what}");
                    if !reason.is_empty() {
                        message = format!("{message}: {reason}");
                    }
                    self.error(Diag::new(message, span));
                }
            }
        }
        self.info.inst_args.insert(id, args.clone());
        args
    }

    fn resolve_fields(&mut self, decls: &[FieldDecl], what: &str) -> Vec<(String, Ty)> {
        let mut fields: Vec<(String, Ty)> = Vec::new();
        for field in decls {
            self.reserved(&field.name, field.span);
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
        let saved = self.enter_type_params(&s.type_params, false);
        let fields = self.resolve_fields(&s.fields, "field");
        self.type_params = saved;
        self.info.structs.get_mut(&s.name).unwrap().fields = fields;
    }

    fn is_copy(&self, ty: &Ty) -> bool {
        self.info.is_copy(ty)
    }

    fn check_copy_structs(&mut self, program: &Program) {
        for item in &program.items {
            let Item::Struct(s) = item else { continue };
            if !s.is_copy {
                continue;
            }
            let fields = self.info.structs[&s.name].fields.clone();
            for ((_, ty), decl) in fields.iter().zip(&s.fields) {
                if !self.is_copy(ty) {
                    self.error(
                        Diag::new(format!("`copy struct {}` has a field of non-copy type `{ty}`", s.name), decl.span)
                            .with_help("copy structs can only contain copy types: `int`, `bool`, `str`, plain enums, functions, other copy structs and their optionals"),
                    );
                }
            }
        }
    }

    fn collect_enum(&mut self, e: &EnumDecl) {
        let saved = self.enter_type_params(&e.type_params, false);
        let mut variants: Vec<VariantInfo> = Vec::new();
        for v in &e.variants {
            if variants.iter().any(|existing| existing.name == v.name) {
                self.error(Diag::new(format!("variant `{}` is declared more than once", v.name), v.span));
                continue;
            }
            self.reserved(&v.name, v.span);
            let fields = self.resolve_fields(&v.fields, "variant field");
            let boxed = vec![false; fields.len()];
            variants.push(VariantInfo { name: v.name.clone(), fields, boxed });
        }
        self.type_params = saved;
        if variants.is_empty() {
            self.error(Diag::new(format!("enum `{}` has no variants", e.name), e.name_span));
        }
        self.info.enums.get_mut(&e.name).unwrap().variants = variants;
    }

    fn collect_interface(&mut self, i: &InterfaceDecl) {
        let saved = self.enter_type_params(&i.type_params, false);
        let mut methods: Vec<(String, MethodSig)> = Vec::new();
        for m in &i.methods {
            self.reserved(&m.name, m.span);
            if m.name == "clone" {
                self.error(Diag::new("`clone` is built in for every type and cannot be an interface method", m.span));
                continue;
            }
            if methods.iter().any(|(n, _)| n == &m.name) {
                self.error(Diag::new(format!("method `{}` is declared more than once in `{}`", m.name, i.name), m.span));
                continue;
            }
            let mut params = Vec::new();
            let mut seen = HashSet::new();
            for p in &m.params {
                if !seen.insert(p.name.clone()) {
                    self.error(Diag::new(format!("parameter `{}` is declared more than once", p.name), p.span));
                }
                params.push((p.name.clone(), p.mode, self.resolve_type(&p.ty)));
            }
            let ret = match &m.ret {
                Some(t) => self.resolve_type(t),
                None => Ty::Unit,
            };
            let sig = FnSig { type_params: Vec::new(), params, ret };
            methods.push((m.name.clone(), MethodSig { recv_mode: m.mode, sig }));
        }
        self.type_params = saved;
        self.info.interfaces.get_mut(&i.name).unwrap().methods = methods;
    }

    /// The type parameters a method gets from its receiver: `T` in `(s: Stack[T])`.
    fn receiver_type_params(&self, receiver: &Param) -> Vec<TypeParam> {
        let TypeKind::App(_, args) = &receiver.ty.kind else { return Vec::new() };
        args.iter()
            .filter_map(|a| match &a.kind {
                TypeKind::Named(n) if !is_builtin_type(n) && self.decl_params(n).is_none() => {
                    Some(TypeParam { name: n.clone(), bounds: Vec::new(), span: a.span })
                }
                _ => None,
            })
            .collect()
    }

    fn collect_method(&mut self, f: &FnDecl) {
        let receiver = f.receiver.as_ref().unwrap();
        if let Some(p) = f.type_params.first() {
            self.error(Diag::new("methods cannot declare their own type parameters yet", p.span)
                .with_help("use a function instead, or the type parameters of the receiver"));
        }
        let recv_params = self.receiver_type_params(receiver);
        let saved = self.enter_type_params(&recv_params, false);
        let recv_ty = self.resolve_type(&receiver.ty);
        if let Ty::Struct(_, args) | Ty::Enum(_, args) = &recv_ty {
            if args.len() != recv_params.len() {
                self.error(Diag::new("the receiver of a method must use type parameters", receiver.ty.span)
                    .with_help("write it like `(s: Stack[T])`; methods for one instantiation, like `Stack[int]`, are not supported"));
            }
        }
        let result = self.collect_method_in_scope(f, receiver, recv_ty, &recv_params);
        self.type_params = saved;
        result
    }

    fn collect_method_in_scope(&mut self, f: &FnDecl, receiver: &Param, recv_ty: Ty, recv_params: &[TypeParam]) {
        let Some(type_name) = recv_ty.type_name().map(str::to_string) else {
            if !recv_ty.is_error() {
                self.error(Diag::new("methods can only be declared on structs and enums", receiver.ty.span));
            }
            return;
        };
        self.reserved(&f.name, f.name_span);
        if f.name == "clone" {
            self.error(Diag::new("`clone` is built in for every type and cannot be redefined", f.name_span));
            return;
        }
        let mut sig = self.fn_sig(f);
        sig.type_params = recv_params.iter().map(|p| (p.name.clone(), Vec::new())).collect();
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
                    v.boxed[i] = self.value_deps_of(ty).iter().any(|t| t == enum_name || self.reaches(t, enum_name));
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
                        .with_help("a struct cannot contain itself; use a list (`[]T`) or an enum, whose recursive fields are boxed"),
                );
            }
        }
        self.info.type_order = order;
    }

    /// Types contained by value in `name`, ignoring boxed enum fields.
    fn unboxed_edges(&self, name: &str) -> Vec<String> {
        if let Some(s) = self.info.structs.get(name) {
            return s.fields.iter().flat_map(|(_, t)| self.value_deps_of(t)).collect();
        }
        let mut out = Vec::new();
        if let Some(e) = self.info.enums.get(name) {
            for v in &e.variants {
                for ((_, ty), boxed) in v.fields.iter().zip(&v.boxed) {
                    if !boxed {
                        out.extend(self.value_deps_of(ty));
                    }
                }
            }
        }
        out
    }

    /// User types stored inline in a value of `ty`. A generic struct also stores
    /// inline the arguments of the parameters it keeps by value (`Box[S]`
    /// holds an `S`). Enums are not followed into their arguments: an enum
    /// field that leads back to the enum is boxed after expansion.
    fn value_deps_of(&self, ty: &Ty) -> Vec<String> {
        match ty {
            Ty::Struct(name, args) => {
                let mut deps = vec![name.clone()];
                for i in self.by_value_params(name, &mut HashSet::new()) {
                    if let Some(arg) = args.get(i) {
                        deps.extend(self.value_deps_of(arg));
                    }
                }
                deps
            }
            Ty::Enum(name, _) => vec![name.clone()],
            Ty::Optional(inner) => self.value_deps_of(inner),
            Ty::Result(value, err) => {
                let mut deps = self.value_deps_of(value);
                deps.extend(self.value_deps_of(err));
                deps
            }
            _ => Vec::new(),
        }
    }

    /// The positions of the type parameters a generic struct stores by value.
    fn by_value_params(&self, name: &str, visiting: &mut HashSet<String>) -> Vec<usize> {
        let Some(s) = self.info.structs.get(name) else { return Vec::new() };
        if !visiting.insert(name.to_string()) {
            return Vec::new();
        }
        let positions = (0..s.params.len())
            .filter(|&i| s.fields.iter().any(|(_, t)| self.holds_param(t, &s.params[i], visiting)))
            .collect();
        visiting.remove(name);
        positions
    }

    fn holds_param(&self, ty: &Ty, param: &str, visiting: &mut HashSet<String>) -> bool {
        match ty {
            Ty::Param(p) => p == param,
            Ty::Optional(inner) => self.holds_param(inner, param, visiting),
            Ty::Result(value, err) => self.holds_param(value, param, visiting) || self.holds_param(err, param, visiting),
            Ty::Struct(name, args) => self
                .by_value_params(name, visiting)
                .iter()
                .any(|&i| args.get(i).is_some_and(|a| self.holds_param(a, param, visiting))),
            _ => false,
        }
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
                targets.extend(s.fields.iter().flat_map(|(_, t)| self.value_deps_of(t)));
            }
            if let Some(e) = self.info.enums.get(&name) {
                for v in &e.variants {
                    targets.extend(v.fields.iter().flat_map(|(_, t)| self.value_deps_of(t)));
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
            Ty::Int | Ty::Bool | Ty::Str | Ty::Error | Ty::List(_) | Ty::Optional(_) | Ty::Map(..) => true,
            Ty::Fn(..) | Ty::Handle(..) | Ty::Json => false,
            Ty::Struct(name, args) => {
                if !visiting.insert(name.clone()) {
                    return true;
                }
                let info = &self.info.structs[name];
                let map = param_map(&info.params, args);
                let result = info.fields.iter().all(|(_, t)| self.has_zero_inner(&t.subst(&map), visiting));
                visiting.remove(name);
                result
            }
            Ty::Enum(..) | Ty::Iface(..) | Ty::Unit | Ty::Never | Ty::Result(..) | Ty::ErrorT | Ty::Param(_) | Ty::Var(_) => false,
        }
    }

    fn fn_sig(&mut self, f: &FnDecl) -> FnSig {
        let saved = (!f.type_params.is_empty()).then(|| self.enter_type_params(&f.type_params, true));
        let mut params = Vec::new();
        let mut seen = HashSet::new();
        for p in &f.params {
            self.reserved(&p.name, p.span);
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
        let type_params = if saved.is_some() { self.type_params.clone() } else { Vec::new() };
        if let Some(saved) = saved {
            self.type_params = saved;
        }
        FnSig { type_params, params, ret }
    }

    fn check_const(&mut self, c: &ConstDecl) {
        let is_literal = match &c.value.kind {
            ExprKind::Int(_) | ExprKind::Bool(_) => true,
            ExprKind::Str(segments) => segments.iter().all(|s| matches!(s, StrSegment::Text(_))),
            _ => false,
        };
        if !is_literal {
            self.check_value(&c.value, None);
            self.error(
                Diag::new("a constant must be a literal in Lu0", c.value.span)
                    .with_help("use an integer, `true`/`false`, or a string without interpolation"),
            );
            self.info.consts.insert(c.name.clone(), Ty::Error);
            return;
        }
        let ty = self.check_value(&c.value, None);
        let ty = match &c.ty {
            Some(declared) => {
                let declared = self.resolve_type(declared);
                if !matches!(declared, Ty::Int | Ty::Bool | Ty::Str | Ty::Error) {
                    self.error(Diag::new("a constant must be an `int`, `bool` or `str`", declared_span(c)));
                }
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
            None => {
                let sig = self.info.fns[&f.name].clone();
                self.type_params = sig.type_params.clone();
                (sig, None)
            }
            Some(receiver) => {
                self.type_params = self.receiver_type_params(receiver).iter().map(|p| (p.name.clone(), Vec::new())).collect();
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
                .insert(receiver.name.clone(), Local { ty: recv_ty.clone(), kind: LocalKind::Param(receiver.mode) });
            self.info.receiver_types.insert(receiver.span.start, recv_ty);
        }
        for (name, mode, ty) in &sig.params {
            self.scopes
                .last_mut()
                .unwrap()
                .insert(name.clone(), Local { ty: ty.clone(), kind: LocalKind::Param(*mode) });
        }
        self.check_block(&f.body);
        self.scopes.pop();

        // A function returning `!` succeeds implicitly when it reaches its end.
        let implicit_ok = sig.ret.is_unit_result();
        if sig.ret != Ty::Unit && !implicit_ok && !sig.ret.is_error() && !block_diverges(&f.body, &self.info) {
            let what = if f.receiver.is_some() { "method" } else { "function" };
            self.error(
                Diag::new(format!("{what} `{}` may finish without returning a `{}`", f.name, sig.ret), f.name_span)
                    .with_help("add a `return` at the end"),
            );
        }
        self.type_params.clear();
    }

    /// The index of the scope that declares `name`.
    fn binding_scope(&self, name: &str) -> Option<usize> {
        self.scopes.iter().rposition(|s| s.contains_key(name))
    }

    fn lookup(&self, name: &str) -> Option<&Local> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }

    fn reserved(&mut self, name: &str, span: Span) {
        if !self.allow_reserved && name.contains("__") && span.start < self.std_from {
            self.error(Diag::new(format!("`{name}`: identifiers containing `__` are reserved for the compiler"), span));
        }
    }

    fn declare_local(&mut self, name: &str, span: Span, local: Local) {
        self.info.local_types.insert(span.start, local.ty.clone());
        self.reserved(name, span);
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
    fn check_value_block(&mut self, block: &Block, expected: Option<&Ty>) -> Ty {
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
            Stmt::Expr(e) => self.check_value(e, expected),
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
                let declared = ty.as_ref().map(|t| self.resolve_type(t));
                let value_ty = match &declared {
                    Some(d) => self.check_against(value, d),
                    None => self.check_value(value, None),
                };
                let value_ty = match value_ty {
                    Ty::Unit | Ty::Never => {
                        self.error(Diag::new("this expression has no value", value.span));
                        Ty::Error
                    }
                    other => other,
                };
                let kind = if *mutable { LocalKind::Var } else { LocalKind::Let };
                if name != "_" {
                    let ty = declared.unwrap_or(value_ty);
                    self.declare_local(name, *name_span, Local { ty, kind });
                }
            }
            Stmt::Assign { target, op, value } => self.check_assign(target, *op, value),
            Stmt::Expr(e) => self.check_stmt_expr(e, true),
            Stmt::Return(value, span) => {
                if self.own_scope().is_some() {
                    self.error(Diag::new("cannot `return` from inside a `scope`", *span)
                        .with_help("the scope waits for its tasks: set a variable, and return after the scope"));
                }
                let expected = self.resolve_vars(&self.ret.clone());
                if expected.has_vars() {
                    // A closure whose result comes from what it returns (`xs.map(fn(x) { ... })`).
                    // An open result (`_`) gives no hint: `none` or `[]` need a written type.
                    let hint = if matches!(expected, Ty::Var(_)) { None } else { Some(&expected) };
                    let ty = match value {
                        Some(v) => self.check_value(v, hint),
                        None => Ty::Unit,
                    };
                    if !self.unify_value(&expected, &ty) {
                        let shown = self.resolve_vars(&expected);
                        let span = value.as_ref().map_or(*span, |v| v.span);
                        self.error(Diag::new(format!("expected `{shown}`, found `{ty}`"), span));
                    }
                    return;
                }
                match value {
                    Some(v) => {
                        if expected == Ty::Unit {
                            self.check_value(v, None);
                            let diag = if self.closures.is_empty() {
                                Diag::new("this function does not return a value", v.span)
                            } else {
                                Diag::new("this closure does not return a value", v.span)
                                    .with_help("declare its result: `fn(...) -> T { ... }`")
                            };
                            self.error(diag);
                        } else {
                            self.check_against(v, &expected);
                        }
                    }
                    None if expected != Ty::Unit && !expected.is_unit_result() && !expected.is_error() => {
                        self.error(Diag::new(format!("this function must return a `{expected}`"), *span));
                    }
                    None => {}
                }
            }
            Stmt::Break(span) | Stmt::Continue(span) => {
                let word = if matches!(stmt, Stmt::Break(_)) { "break" } else { "continue" };
                if self.in_loop_header {
                    self.error(Diag::new(format!("`{word}` cannot be used in a loop header"), *span));
                } else if self.own_scope().is_some_and(|f| f.loop_depth == self.loop_depth) && self.loop_depth > 0 {
                    self.error(Diag::new(format!("`{word}` cannot leave a `scope`"), *span)
                        .with_help("the scope waits for its tasks: leave the loop after the scope"));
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
            // `<-done` waits for a value and drops it.
            ExprKind::Spawn(_) | ExprKind::Send { .. } | ExprKind::Recv(_) | ExprKind::Select(_) | ExprKind::Scope(_) => {
                self.check_value(e, None);
            }
            ExprKind::If { .. } => {
                self.check_if(e, false, None);
            }
            ExprKind::Match { .. } => {
                self.check_match(e, false, None);
            }
            ExprKind::TryCatch { .. } => {
                self.check_try(e, false, None);
            }
            ExprKind::Or { .. } => {
                self.check_or(e, false, None);
            }
            ExprKind::Propagate(_) => {
                self.check_value(e, None);
            }
            ExprKind::Call { .. } | ExprKind::MethodCall { .. } => {
                let ty = self.check_value(e, None);
                // `Enum.Variant(...)` builds a value; it is not a call with effects.
                if strict && self.info.variant_refs.contains_key(&e.id) {
                    self.error(
                        Diag::new("the result of this expression is unused", e.span)
                            .with_help("assign it with `let`, or remove it"),
                    );
                }
                if matches!(ty, Ty::Result(..)) {
                    self.error(
                        Diag::new("the error of this call is not handled", e.span)
                            .with_help("propagate it with `?`, or handle it with `or err { ... }`"),
                    );
                }
            }
            _ => {
                self.check_value(e, None);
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
        let mut borrowed: Option<(Vec<String>, Option<usize>)> = None;
        match &f.kind {
            ForKind::Infinite => {}
            ForKind::Cond(cond) => {
                self.check_against(cond, &Ty::Bool);
            }
            ForKind::Range { var, var_span, start, end } => {
                self.check_against(start, &Ty::Int);
                self.check_against(end, &Ty::Int);
                if var != "_" {
                    self.declare_local(var, *var_span, Local { ty: Ty::Int, kind: LocalKind::LoopVar });
                }
            }
            ForKind::Each { var, var_span, owned, iter } => {
                let iter_ty = self.check_value(iter, None);
                let item_ty = match &iter_ty {
                    Ty::List(item) => (**item).clone(),
                    // Receives until the channel is closed.
                    Ty::Handle(Handle::Chan, item) if !owned => (**item).clone(),
                    Ty::Handle(Handle::Chan, _) => {
                        self.error(Diag::new("received values are already owned: write `for x in channel`", iter.span));
                        Ty::Error
                    }
                    Ty::Error => Ty::Error,
                    Ty::Str => {
                        self.error(Diag::new("cannot iterate over a `str`", iter.span)
                            .with_help("iterate over its bytes with `for i in 0..s.len() { s.byte(i) }`"));
                        Ty::Error
                    }
                    Ty::Map(..) => {
                        self.error(Diag::new("cannot iterate over a map directly", iter.span)
                            .with_help("iterate over `m.keys()` or `m.values()`"));
                        Ty::Error
                    }
                    other => {
                        self.error(Diag::new(format!("cannot iterate over a value of type `{other}`"), iter.span)
                            .with_help("`for x in ...` works on lists; use `for i in a..b` for numbers"));
                        Ty::Error
                    }
                };
                if !owned && !matches!(iter_ty, Ty::Handle(..)) {
                    borrowed = place_path(iter).map(|p| {
                        let scope = self.binding_scope(p[0]);
                        (p.into_iter().map(str::to_string).collect(), scope)
                    });
                }
                if var != "_" {
                    self.declare_local(var, *var_span, Local { ty: item_ty, kind: LocalKind::LoopVar });
                }
            }
        }
        self.in_loop_header = false;
        let has_borrow = borrowed.is_some();
        if let Some(path) = borrowed {
            self.iter_borrows.push(path);
        }
        self.loop_depth += 1;
        self.check_block(&f.body);
        self.loop_depth -= 1;
        if has_borrow {
            self.iter_borrows.pop();
        }
        self.in_loop_header = saved_header;
        self.scopes.pop();
    }

    fn check_assign(&mut self, target: &Expr, op: AssignOp, value: &Expr) {
        let target_ty = self.check_value(target, None);
        if let Err(diag) = self.check_place(target) {
            self.error(diag);
        }
        match op {
            AssignOp::Set => {
                self.check_against(value, &target_ty);
            }
            AssignOp::Add if target_ty == Ty::Str => {
                self.check_against(value, &Ty::Str);
            }
            _ => {
                self.expect_type(&target_ty, &Ty::Int, target.span);
                self.check_against(value, &Ty::Int);
            }
        }
    }

    /// Checks that `expr` is a place rooted in a mutable binding, and not
    /// borrowed by an enclosing `for` loop.
    fn check_place(&mut self, expr: &Expr) -> Result<(), Diag> {
        if let Some(path) = place_path(expr) {
            for (borrow, scope) in &self.iter_borrows {
                let borrow: Vec<&str> = borrow.iter().map(String::as_str).collect();
                if overlaps(&path, &borrow) && self.binding_scope(path[0]) == *scope {
                    return Err(Diag::new(
                        format!("cannot modify `{}` while iterating over it", show_path(&borrow)),
                        expr.span,
                    )
                    .with_help("collect the changes in another list and apply them after the loop"));
                }
            }
        }
        self.check_place_root(expr)?;
        match place_path(expr) {
            Some(path) => {
                if let Some(index) = self.binding_scope(path[0]) {
                    self.note_scope_access(path[0], index, true);
                }
                self.note_capture_mutation(path[0], expr.span)
            }
            None => Ok(()),
        }
    }

    /// Records a use (or a write) of `name`, declared in scope `index`, by
    /// the own code of each enclosing `scope` it is declared outside of
    /// (inside one of the scope's tasks, the task records it as a capture).
    fn note_scope_access(&mut self, name: &str, index: usize, write: bool) {
        for (i, frame) in self.task_scopes.iter_mut().enumerate() {
            if index >= frame.scope_index {
                continue;
            }
            let in_own_task = self.closures.get(frame.closure_depth).is_some_and(|c| c.task == Some(Some(i)));
            if !in_own_task {
                if write {
                    frame.writes.insert(name.to_string());
                } else {
                    frame.reads.insert(name.to_string());
                }
            }
        }
    }

    /// The innermost `scope` whose own code (outside any closure) is being checked.
    fn own_scope(&self) -> Option<&ScopeFrame> {
        self.task_scopes.last().filter(|f| f.closure_depth == self.closures.len())
    }

    /// `scope { ... }`: checks the body, then that its tasks and its own code
    /// never write a borrowed variable another of them uses.
    fn check_scope(&mut self, body: &Block) {
        self.task_scopes.push(ScopeFrame {
            scope_index: self.scopes.len(),
            closure_depth: self.closures.len(),
            loop_depth: self.loop_depth,
            try_count: self.try_errors.len(),
            reads: HashSet::new(),
            writes: HashSet::new(),
            tasks: Vec::new(),
        });
        self.check_block(body);
        let frame = self.task_scopes.pop().unwrap();
        let first = |set: &HashSet<String>, other: &HashSet<String>| {
            let mut common: Vec<&String> = set.intersection(other).collect();
            common.sort();
            common.first().map(|n| n.to_string())
        };
        for (i, task) in frame.tasks.iter().enumerate() {
            let mut names: Vec<&String> = task.writes.iter().collect();
            names.sort();
            if let (true, Some(name)) = (task.in_loop, names.first()) {
                self.error(
                    Diag::new(format!("`{name}` is modified by a task spawned in a loop: the tasks would write it at the same time"), task.span)
                        .with_help("give each task its own result (`t.wait()`, a channel), or use a `Mutex`"),
                );
                continue;
            }
            let conflict = frame.tasks[i + 1..].iter().find_map(|other| {
                first(&task.writes, &other.reads).or_else(|| first(&task.writes, &other.writes)).or_else(|| first(&other.writes, &task.reads))
            });
            if let Some(name) = conflict {
                self.error(
                    Diag::new(format!("`{name}` is used by two tasks of this scope, and one of them modifies it"), task.span)
                        .with_help("give each task its own variable, or use a `Mutex`"),
                );
                continue;
            }
            if let Some(name) = first(&task.writes, &frame.reads).or_else(|| first(&task.writes, &frame.writes)) {
                self.error(
                    Diag::new(format!("`{name}` is modified by a task while the scope's own code also uses it"), task.span)
                        .with_help("use it after the `scope`, when every task has finished"),
                );
            } else if let Some(name) = first(&task.reads, &frame.writes) {
                self.error(
                    Diag::new(format!("`{name}` is read by a task while the scope's own code modifies it"), task.span)
                        .with_help("modify it before or after the `scope`"),
                );
            }
        }
    }

    fn check_handle_new(&mut self, handle: Handle, span: Span, type_args: &[TypeExpr], args: &[Arg], expected: Option<&Ty>) -> Ty {
        let name = handle.name();
        if args.len() != 1 {
            self.error(Diag::new(format!("`{name}` takes 1 argument, but {} were given", args.len()), span));
            for arg in args {
                self.check_value(&arg.expr, None);
            }
            return Ty::Error;
        }
        let arg = &args[0];
        if arg.mut_mark {
            self.error(Diag::new(format!("`{name}` does not take `mut` arguments"), arg.expr.span));
        }
        // The value moves into the handle.
        self.info.arg_modes.insert(arg.expr.id, Mode::Own);
        let wanted = match (type_args, expected) {
            ([t], _) => Some(self.resolve_type(t)),
            ([], Some(Ty::Handle(h, inner))) if *h == handle => Some((**inner).clone()),
            ([], _) => None,
            _ => {
                self.error(Diag::new(format!("`{name}` takes one type argument"), span));
                None
            }
        };
        if handle == Handle::Atomic {
            self.check_against(&arg.expr, &Ty::Int);
            return Ty::Handle(handle, Box::new(Ty::Int));
        }
        let value = match &wanted {
            Some(t) => self.check_against(&arg.expr, t),
            None => self.check_value(&arg.expr, None),
        };
        let value = wanted.unwrap_or(value);
        if !value.has_value() {
            self.error(Diag::new("this expression has no value", arg.expr.span));
            return Ty::Error;
        }
        Ty::Handle(handle, Box::new(value))
    }

    fn check_json(&mut self, expr: &Expr, op: JsonOp, callee: &str, span: Span, type_args: &[TypeExpr], args: &[Arg], expected: Option<&Ty>) -> Ty {
        let arity = match op {
            JsonOp::Encode | JsonOp::Decode | JsonOp::Parse | JsonOp::Output => 1,
            _ => 0,
        };
        if args.len() != arity {
            self.error(Diag::new(format!("`{callee}` takes {arity} argument{}, but {} were given", if arity == 1 { "" } else { "s" }, args.len()), span));
            for arg in args {
                self.check_value(&arg.expr, None);
            }
            return Ty::Error;
        }
        for arg in args {
            self.info.arg_modes.insert(arg.expr.id, Mode::Read);
            if arg.mut_mark {
                self.error(Diag::new(format!("`{callee}` does not take `mut` arguments"), arg.expr.span));
            }
        }
        let ty = match op {
            JsonOp::Encode => self.check_value(&args[0].expr, None),
            JsonOp::Parse => {
                self.check_against(&args[0].expr, &Ty::Str);
                Ty::Json
            }
            _ => {
                let ty = match (type_args, expected) {
                    ([t], _) => self.resolve_type(t),
                    ([], Some(Ty::Result(value, _))) if matches!(op, JsonOp::Decode | JsonOp::Output) => (**value).clone(),
                    _ => {
                        self.error(Diag::new(format!("write the type: `{callee}[T](...)`"), span));
                        Ty::Error
                    }
                };
                if !args.is_empty() {
                    self.check_against(&args[0].expr, &Ty::Str);
                }
                ty
            }
        };
        if let Some(problem) = self.schema_problem(&ty, &mut HashSet::new()) {
            // The input of a tool (see `tools`): reported once, about the tool.
            let tool = match &ty {
                Ty::Struct(name, _) => name.strip_suffix("__args"),
                _ => None,
            };
            let message = match tool {
                Some(tool) => format!("the parameters of the tool `{tool}` must have a JSON form: {problem}"),
                None if op == JsonOp::CheckSchema => format!("the output type of an agent must have a JSON form, but `{ty}` does not: {problem}"),
                None => format!("this value must have a JSON form, but `{ty}` does not: {problem}"),
            };
            if tool.is_none() || op == JsonOp::Decode {
                self.error(Diag::new(message, span)
                    .with_help("JSON types are `int`, `bool`, `str`, `Json`, lists, optionals, maps with `str` keys, enums without payloads, and structs of those"));
            }
        }
        self.info.json_calls.insert(expr.id, (op, ty.clone()));
        match op {
            JsonOp::Encode => Ty::Str,
            JsonOp::Decode | JsonOp::Output => Ty::fallible(ty),
            JsonOp::Schema => Ty::Json,
            JsonOp::Parse => Ty::fallible(Ty::Json),
            JsonOp::OutputSchema => Ty::Optional(Box::new(Ty::Json)),
            JsonOp::CheckSchema => Ty::Unit,
        }
    }

    /// Why a type has no JSON form, if it has none.
    fn schema_problem(&self, ty: &Ty, visiting: &mut HashSet<Ty>) -> Option<String> {
        match ty {
            // A type parameter is checked in each expansion.
            Ty::Int | Ty::Bool | Ty::Str | Ty::Json | Ty::Error | Ty::Param(_) | Ty::Var(_) => None,
            Ty::List(t) | Ty::Optional(t) => self.schema_problem(t, visiting),
            Ty::Map(k, v) if **k == Ty::Str => self.schema_problem(v, visiting),
            Ty::Map(..) => Some("map keys must be `str`".to_string()),
            Ty::Struct(name, args) => {
                if !visiting.insert(ty.clone()) {
                    return None;
                }
                let info = &self.info.structs[name];
                let map = param_map(&info.params, args);
                let problem = info
                    .fields
                    .iter()
                    .find_map(|(f, t)| self.schema_problem(&t.subst(&map), visiting).map(|p| format!("field `{f}`: {p}")));
                visiting.remove(ty);
                problem
            }
            Ty::Enum(name, _) if self.info.enums[name].is_plain() => None,
            Ty::Enum(name, _) => Some(format!("the enum `{name}` has variants with fields")),
            other => Some(format!("`{other}` has no JSON form")),
        }
    }

    /// `spawn { ... }`: the body of a task, which returns a `T` (or nothing).
    fn check_spawn(&mut self, expr: &Expr, c: &Closure) -> Ty {
        let result = self.fresh_var();
        let expected = Ty::Fn(Vec::new(), Box::new(result));
        match self.check_closure(expr, c, Some(&expected), true) {
            Ty::Fn(_, ret) => Ty::Handle(Handle::Task, ret),
            _ => Ty::Error,
        }
    }

    /// The item type of a channel.
    fn chan_item(&mut self, chan: &Expr) -> Ty {
        match self.check_value(chan, None) {
            Ty::Handle(Handle::Chan, item) => *item,
            Ty::Error => Ty::Error,
            other => {
                self.error(Diag::new(format!("expected a channel, found `{other}`"), chan.span));
                Ty::Error
            }
        }
    }

    fn check_select(&mut self, expr: &Expr, arms: &[SelectArm]) {
        if arms.is_empty() {
            self.error(Diag::new("`select` needs at least one case", expr.span));
        }
        let mut timeouts = 0;
        for arm in arms {
            self.scopes.push(HashMap::new());
            match &arm.kind {
                SelectKind::Recv { binding, chan } => {
                    let item = self.chan_item(chan);
                    if let Some((name, span)) = binding {
                        if name != "_" {
                            self.declare_local(name, *span, Local { ty: Ty::Optional(Box::new(item)), kind: LocalKind::Let });
                        }
                    }
                }
                SelectKind::Send { chan, value } => {
                    let item = self.chan_item(chan);
                    self.check_against(value, &item);
                }
                SelectKind::After(ms) => {
                    timeouts += 1;
                    if timeouts > 1 {
                        self.error(Diag::new("a `select` has at most one `after` case", arm.span));
                    }
                    self.check_against(ms, &Ty::Int);
                }
            }
            match &arm.body {
                ArmBody::Expr(e) => self.check_stmt_expr(e, false),
                ArmBody::Block(b) => self.check_block(b),
            }
            self.scopes.pop();
        }
    }

    /// A closure modifying a variable it captures: only allowed when the
    /// closure does not escape (it borrows the variable then).
    fn note_capture_mutation(&mut self, name: &str, span: Span) -> Result<(), Diag> {
        let Some(index) = self.binding_scope(name) else { return Ok(()) };
        for ctx in self.closures.iter_mut().rev() {
            if ctx.scope_base <= index {
                break;
            }
            // A task owns what it moved in, and borrows the rest exclusively
            // (checked at the end of its `scope`).
            if ctx.escaping && ctx.task.is_none() {
                return Err(Diag::new(format!("cannot modify `{name}` inside a closure that escapes"), span).with_help(format!(
                    "a closure stored, returned or passed as `own` keeps its own copy of `{name}`; only one passed directly to a function-typed parameter (`f: fn(...)`) can modify it"
                )));
            }
            ctx.mutated.insert(name.to_string());
        }
        Ok(())
    }

    /// Looks up a variable for a use, recording it as a capture of every
    /// closure between the use and the variable's declaration.
    fn use_local(&mut self, name: &str, span: Span) -> Option<Local> {
        let index = self.binding_scope(name)?;
        let local = self.scopes[index][name].clone();
        let mut borrowed_capture = false;
        for ctx in self.closures.iter_mut().rev() {
            if ctx.scope_base <= index {
                break;
            }
            borrowed_capture |= !ctx.borrows(index, &self.task_scopes) && local.is_borrowed_fn();
            if !ctx.captures.iter().any(|(n, _)| n == name) {
                ctx.captures.push((name.to_string(), local.ty.clone()));
            }
        }
        // Calling a borrowed function may modify what its closure borrows.
        self.note_scope_access(name, index, local.is_borrowed_fn());
        if borrowed_capture && !self.allow_reserved {
            self.error(
                Diag::new(format!("the borrowed function `{name}` cannot be used by a closure that escapes"), span)
                    .with_help(format!("take it as `own` to keep it: `{name}: own {}`", local.ty)),
            );
        }
        Some(local)
    }

    fn check_place_root(&self, expr: &Expr) -> Result<(), Diag> {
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
                        LocalKind::MatchBinding => "match and `if let` bindings are read-only".to_string(),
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
            ExprKind::Field(base, ..) if !self.is_variant_ref(base) => self.check_place_root(base),
            ExprKind::Index(base, _) => self.check_place_root(base),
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
            ExprKind::TypePath(name, _) => self.info.enums.contains_key(name),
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

    /// Checks `expr` where a value of type `expected` is required.
    fn check_against(&mut self, expr: &Expr, expected: &Ty) -> Ty {
        let ty = self.check_value(expr, Some(expected));
        self.expect_type(&ty, expected, expr.span);
        ty
    }

    /// Checks an expression used as a value. `expected` is the type the
    /// context wants, if known: it types `none` and `[]`, and lets a `T` be
    /// used as a `?T`. Returns the type after that coercion.
    fn check_value(&mut self, expr: &Expr, expected: Option<&Ty>) -> Ty {
        let ty = self.check_expr(expr, expected);
        let Some(target) = expected else { return ty };
        if let Some(make) = self.hints.coercions.get(&expr.id) {
            let coercion = make(target.clone());
            // A boxing hint from the generic body does not apply when `T` was
            // instantiated with the interface itself: that value is already boxed,
            // so the ordinary rules below decide (wrapping it, if needed).
            let already_boxed = coercion.iface().is_some_and(|iface| ty.fits(iface));
            if !ty.is_error() && !already_boxed {
                self.info.coercions.insert(expr.id, coercion);
                return target.clone();
            }
        }
        // A value that already has the expected type is never converted. Otherwise
        // the rules depend only on the types, so they give the same result in a
        // generic body and in each of its expansions (where `T` may be `?int`).
        if matches!(ty, Ty::Error | Ty::Never | Ty::Unit) || ty.fits(target) {
            return ty;
        }
        let boxable = matches!(ty, Ty::Struct(..) | Ty::Enum(..) | Ty::Param(_));
        let user_iface = |t: &Ty| matches!(t, Ty::Iface(name, _) if !is_builtin_bound(name));
        let coercion = match target {
            // A struct or enum (or a type parameter bounded by it) used as an
            // interface value, possibly inside `?I` or `I!`.
            Ty::Iface(..) | Ty::Optional(_) | Ty::Result(..) if boxable && user_iface(peel_wrapper(target)) => {
                let iface = peel_wrapper(target);
                match self.meets(&ty, iface) {
                    Ok(()) => match target {
                        Ty::Optional(_) => Coercion::DynSome(target.clone()),
                        Ty::Result(..) => Coercion::DynOk(target.clone()),
                        _ => Coercion::Dyn(target.clone()),
                    },
                    // Not a success in `I!E`, but maybe the failure.
                    Err(_) if matches!(target, Ty::Result(_, err) if ty.fits(err)) => Coercion::Err(target.clone()),
                    Err(reason) => {
                        self.error(Diag::new(format!("`{ty}` cannot be used as `{iface}`: {reason}"), expr.span));
                        return target.clone();
                    }
                }
            }
            // A struct or enum used as the interface error of a `T!I`.
            Ty::Result(inner, err) if boxable && user_iface(err) && !ty.fits(inner) => match self.meets(&ty, err) {
                Ok(()) => Coercion::DynErr(target.clone()),
                Err(reason) => {
                    self.error(Diag::new(format!("`{ty}` cannot be used as `{err}`: {reason}"), expr.span));
                    return target.clone();
                }
            },
            Ty::Iface(name, _) if !is_builtin_bound(name) && !matches!(ty, Ty::Iface(..)) => {
                self.error(Diag::new(format!("expected `{target}`, found `{ty}`"), expr.span)
                    .with_help("only structs and enums can be used as interface values"));
                return target.clone();
            }
            Ty::Optional(inner) if ty.fits(inner) => Coercion::Some(target.clone()),
            // In a `T!E` context, a `T` is the success and an `E` the failure;
            // success comes first.
            Ty::Result(inner, _) if ty.fits(inner) => Coercion::Ok(target.clone()),
            // `return n` in a `?int!` function: a success holding a present value.
            Ty::Result(inner, _) if matches!(inner.as_ref(), Ty::Optional(o) if ty.fits(o)) => Coercion::OkSome(target.clone()),
            Ty::Result(_, err) if ty.fits(err) => Coercion::Err(target.clone()),
            _ => return ty,
        };
        self.info.coercions.insert(expr.id, coercion);
        target.clone()
    }

    fn check_expr(&mut self, expr: &Expr, expected: Option<&Ty>) -> Ty {
        // `none`, `[]` and `{}` in a `T!` context are typed by the success type.
        let lit_expected = match expected {
            Some(Ty::Result(inner, _)) => Some(inner.as_ref()),
            other => other,
        };
        let ty = match &expr.kind {
            ExprKind::Int(_) => Ty::Int,
            ExprKind::Bool(_) => Ty::Bool,
            ExprKind::Str(segments) => {
                for segment in segments {
                    if let StrSegment::Expr(e) = segment {
                        let ty = self.check_value(e, None);
                        if !matches!(ty, Ty::Int | Ty::Bool | Ty::Str | Ty::Error) {
                            self.error(Diag::new(format!("cannot interpolate a value of type `{ty}`"), e.span));
                        }
                    }
                }
                Ty::Str
            }
            ExprKind::None => match lit_expected {
                Some(t @ Ty::Optional(_)) => t.clone(),
                Some(Ty::Error) => Ty::Error,
                Some(other) => {
                    self.error(Diag::new(format!("`none` is not a value of type `{other}`"), expr.span)
                        .with_help(format!("only optional types can be `none`; use `?{other}`")));
                    Ty::Error
                }
                None => {
                    self.error(Diag::new("cannot infer the type of `none`", expr.span)
                        .with_help("give it a type: `let x: ?int = none`"));
                    Ty::Error
                }
            },
            ExprKind::List(items) => self.check_list(items, lit_expected, expr.span),
            ExprKind::Map(entries) => self.check_map(entries, lit_expected, expr.span),
            ExprKind::Propagate(inner) => self.check_propagate(inner, expr.span),
            ExprKind::Or { .. } => self.check_or(expr, true, expected),
            ExprKind::TryCatch { .. } => self.check_try(expr, true, expected),
            ExprKind::Ident(name) => self.check_ident(expr, name),
            ExprKind::Closure(c) => self.check_closure(expr, c, expected, false),
            ExprKind::Spawn(c) => self.check_spawn(expr, c),
            ExprKind::ChanNew { item, cap } => {
                let item = self.resolve_type(item);
                if let Some(cap) = cap {
                    self.check_against(cap, &Ty::Int);
                }
                Ty::Handle(Handle::Chan, Box::new(item))
            }
            ExprKind::Send { chan, value } => {
                let item = self.chan_item(chan);
                self.check_against(value, &item);
                Ty::Unit
            }
            ExprKind::Recv(chan) => Ty::Optional(Box::new(self.chan_item(chan))),
            ExprKind::Select(arms) => {
                self.check_select(expr, arms);
                Ty::Unit
            }
            ExprKind::Scope(body) => {
                self.check_scope(body);
                Ty::Unit
            }
            ExprKind::Unary(op, operand) => {
                let expected = if *op == UnOp::Neg { Ty::Int } else { Ty::Bool };
                self.check_against(operand, &expected);
                expected
            }
            ExprKind::Binary(op, left, right) => self.check_binary(*op, left, right),
            ExprKind::Call { callee, callee_span, type_args, args } => {
                self.check_call(expr, callee, *callee_span, type_args, args, expected)
            }
            ExprKind::TypePath(name, _) => {
                self.error(Diag::new(format!("`{name}[...]` is a type, not a value"), expr.span)
                    .with_help(format!("build a value with `{name}[...].Variant` or `{name}[...]{{ ... }}`")));
                Ty::Error
            }
            ExprKind::Field(base, field, field_span) => {
                if self.is_variant_ref(base) {
                    self.check_variant(expr, base, field, *field_span, None, expected)
                } else {
                    self.check_field(base, field, *field_span)
                }
            }
            ExprKind::Index(base, index) => {
                let base_ty = self.check_value(base, None);
                self.check_against(index, &Ty::Int);
                match base_ty {
                    Ty::List(item) => *item,
                    Ty::Error => Ty::Error,
                    Ty::Str => {
                        self.error(Diag::new("strings cannot be indexed", base.span)
                            .with_help("read a byte with `s.byte(i)`, or a part with `s.slice(start, end)`"));
                        Ty::Error
                    }
                    other => {
                        self.error(Diag::new(format!("cannot index a value of type `{other}`"), base.span));
                        Ty::Error
                    }
                }
            }
            ExprKind::MethodCall { receiver, method, method_span, args } => {
                if let Some(module) = self.module_ref(receiver) {
                    self.check_module_call(expr, &module, method, *method_span, args, expected)
                } else if self.is_variant_ref(receiver) {
                    self.check_variant(expr, receiver, method, *method_span, Some(args), expected)
                } else {
                    self.check_method_call(expr, receiver, method, *method_span, args)
                }
            }
            ExprKind::StructLit { name, type_args, fields } => {
                let ty = self.check_struct_lit(expr, name, type_args, fields, expected);
                // The answers of an agent are decoded from JSON.
                if let Ty::Struct(s, args) = &ty {
                    if s == "Agent" && self.info.interfaces.contains_key("Model") {
                        if let Some(problem) = args.first().and_then(|t| self.schema_problem(t, &mut HashSet::new())) {
                            self.error(Diag::new(format!("the answers of an agent must have a JSON form, but `{}` does not: {problem}", args[0]), expr.span)
                                .with_help("JSON types are `int`, `bool`, `str`, `Json`, lists, optionals, maps with `str` keys, enums without payloads, and structs of those"));
                        }
                    }
                }
                ty
            }
            ExprKind::If { .. } => self.check_if(expr, true, expected),
            ExprKind::Match { .. } => self.check_match(expr, true, expected),
        };
        self.record(expr, ty)
    }

    /// Expressions typed by their context: `[]`, `{}`, `none`, and variants of
    /// generic enums written without type arguments.
    fn needs_context(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::List(items) => items.is_empty(),
            ExprKind::Map(entries) => entries.is_empty(),
            ExprKind::None => true,
            ExprKind::Closure(c) => c.ret.is_none() || c.params.iter().any(|p| p.ty.is_none()),
            // A unit variant (`Maybe.Nothing`); with arguments, those type it.
            ExprKind::Field(base, ..) => matches!(
                &base.kind,
                ExprKind::Ident(n) if self.lookup(n).is_none() && self.info.enums.get(n).is_some_and(|e| !e.params.is_empty())
            ),
            _ => false,
        }
    }

    fn check_list(&mut self, items: &[Expr], expected: Option<&Ty>, span: Span) -> Ty {
        let item_ty = match expected {
            Some(Ty::List(item)) => Some((**item).clone()),
            Some(Ty::Optional(inner)) => match inner.as_ref() {
                Ty::List(item) => Some((**item).clone()),
                _ => None,
            },
            _ => None,
        };
        if let Some(item_ty) = item_ty {
            for item in items {
                self.check_against(item, &item_ty);
            }
            return Ty::List(Box::new(item_ty));
        }
        if items.is_empty() {
            self.error(Diag::new("cannot infer the type of `[]`", span)
                .with_help("give it a type: `let xs: []int = []`"));
            return Ty::Error;
        }
        // The item type comes from the first item that does not need a context
        // (`[Maybe.Nothing, Maybe.Just(4)]` is typed by the second one).
        let source = items.iter().position(|e| !self.needs_context(e)).unwrap_or(0);
        let item_ty = self.check_value(&items[source], None);
        if !item_ty.has_value() {
            self.error(Diag::new("this expression has no value", items[source].span));
            return Ty::Error;
        }
        for (i, item) in items.iter().enumerate() {
            if i != source {
                self.check_against(item, &item_ty);
            }
        }
        Ty::List(Box::new(item_ty))
    }

    fn check_map(&mut self, entries: &[(Expr, Expr)], expected: Option<&Ty>, span: Span) -> Ty {
        let known = match expected {
            Some(Ty::Map(k, v)) => Some(((**k).clone(), (**v).clone())),
            _ => None,
        };
        let (key_ty, value_ty) = match known {
            Some(kv) => kv,
            None => {
                let Some((first_key, first_value)) = entries.first() else {
                    self.error(Diag::new("cannot infer the type of `{}`", span)
                        .with_help("give it a type: `let m: map[str]int = {}`"));
                    return Ty::Error;
                };
                let k = self.check_value(first_key, None);
                let v = self.check_value(first_value, None);
                if !matches!(k, Ty::Int | Ty::Str | Ty::Error) {
                    self.error(Diag::new(format!("map keys must be `int` or `str`, found `{k}`"), first_key.span));
                }
                for (key, value) in &entries[1..] {
                    self.check_against(key, &k);
                    self.check_against(value, &v);
                }
                return Ty::Map(Box::new(k), Box::new(v));
            }
        };
        for (key, value) in entries {
            self.check_against(key, &key_ty);
            self.check_against(value, &value_ty);
        }
        Ty::Map(Box::new(key_ty), Box::new(value_ty))
    }

    /// `fallible?`: the success value; the error goes to the enclosing `catch`
    /// or is returned from the enclosing function.
    fn check_propagate(&mut self, inner: &Expr, span: Span) -> Ty {
        let ty = self.check_value(inner, None);
        let (value, err) = match ty {
            Ty::Result(value, err) => (*value, *err),
            Ty::Error => return Ty::Error,
            Ty::Optional(_) => {
                self.error(Diag::new("`?` works on fallible values (`T!`), not optionals", span)
                    .with_help("use `??` for a default, or `if let` to unwrap"));
                return Ty::Error;
            }
            other => {
                self.error(Diag::new(format!("`?` needs a fallible value (`T!`), found `{other}`"), span));
                return Ty::Error;
            }
        };
        if self.own_scope().is_some_and(|f| f.try_count == self.try_errors.len()) {
            self.error(Diag::new("`?` cannot leave a `scope`", span)
                .with_help("handle the error with `or`, or with a `try` inside the scope"));
        }
        if let Some(frame) = self.try_errors.last_mut() {
            // The `catch` decides how errors arrive (see `check_try`).
            frame.push((err, span));
            return value;
        }
        match self.ret.clone() {
            Ty::Result(_, wanted) => self.check_error_conversion(&err, &wanted, span),
            Ty::Error => {}
            _ => self.error(Diag::new("`?` can only be used in a function that returns `T!`, or inside `try`", span)
                .with_help("change the return type to `T!` (or `!`), or handle the error with `or err { ... }`")),
        }
        value
    }

    /// An error of type `from` arriving where `to` is expected: the same type,
    /// or a typed error converted to the general `Error` by its `message()`.
    fn check_error_conversion(&mut self, from: &Ty, to: &Ty, span: Span) {
        if from == to || from.is_error() || to.is_error() {
            return;
        }
        if *to != Ty::ErrorT {
            self.error(Diag::new(format!("`?` cannot turn an error of type `{from}` into a `{to}`"), span)
                .with_help(format!("handle it with `or err {{ ... }}` and return a `{to}`")));
            return;
        }
        let converts = self.method_sig(from, "message").is_some_and(|m| {
            m.recv_mode == Mode::Read && m.sig.params.is_empty() && m.sig.ret == Ty::Str
        });
        if !converts {
            let help = if from.type_name().is_some() {
                format!("add `fn (e: {from}) message() -> str`, or handle the error with `or err {{ ... }}`")
            } else {
                "handle the error with `or err { ... }` and return an `error(...)`".to_string()
            };
            self.error(Diag::new(format!("`{from}` cannot be converted to `Error`: it has no method `message() -> str`"), span)
                .with_help(help));
        }
    }

    /// `fallible or fallback` and `fallible or err { ... }`.
    fn check_or(&mut self, expr: &Expr, want_value: bool, _expected: Option<&Ty>) -> Ty {
        let ExprKind::Or { value, binding, handler } = &expr.kind else { unreachable!() };
        // No coercion on the left: it must already be fallible.
        let ty = self.check_value(value, None);
        let err_ty = match &ty {
            Ty::Result(_, err) => (**err).clone(),
            _ => Ty::Error,
        };
        let inner = match ty {
            Ty::Result(inner, _) => *inner,
            Ty::Error => Ty::Error,
            other => {
                let mut diag = Diag::new(format!("`or` needs a fallible value (`T!`), found `{other}`"), value.span);
                if matches!(other, Ty::Optional(_)) {
                    diag = diag.with_help("for optionals, use `??`");
                }
                self.error(diag);
                Ty::Error
            }
        };
        let result = match handler {
            OrHandler::Value(fallback) => {
                if inner == Ty::Unit {
                    self.error(Diag::new("this call returns no value, so `or` needs a handler block", fallback.span)
                        .with_help("write `or err { ... }`"));
                    self.check_value(fallback, None);
                    Ty::Unit
                } else {
                    // The fallback may also leave: `x or panic("...")`.
                    let ty = self.check_value(fallback, Some(&inner));
                    if ty != Ty::Never {
                        self.expect_type(&ty, &inner, fallback.span);
                    }
                    inner.clone()
                }
            }
            OrHandler::Block(block) => {
                self.scopes.push(HashMap::new());
                if let Some((name, span)) = binding {
                    if name != "_" {
                        self.declare_local(name, *span, Local { ty: err_ty.clone(), kind: LocalKind::MatchBinding });
                    }
                }
                let ty = if want_value && inner.has_value() {
                    let handled = self.check_value_block(block, Some(&inner));
                    if unify(&handled, &inner).is_none() || (!handled.fits(&inner) && handled != Ty::Never) {
                        self.error(Diag::new(
                            format!("the `or` block must produce a `{inner}` or leave (`return`, `break`, `panic`)"),
                            block.span,
                        ));
                    }
                    inner.clone()
                } else {
                    self.check_block(block);
                    if inner.has_value() { inner.clone() } else { Ty::Unit }
                };
                self.scopes.pop();
                ty
            }
        };
        if !want_value {
            return self.record(expr, Ty::Unit);
        }
        self.record(expr, result)
    }

    /// `try { ... } catch err { ... }`: inside `try`, `?` jumps to `catch`.
    fn check_try(&mut self, expr: &Expr, want_value: bool, expected: Option<&Ty>) -> Ty {
        let ExprKind::TryCatch { body, binding, handler } = &expr.kind else { unreachable!() };
        self.try_depth += 1;
        self.try_errors.push(Vec::new());
        let body_ty = if want_value { self.check_value_block(body, expected) } else {
            self.check_block(body);
            Ty::Unit
        };
        self.try_depth -= 1;
        // One error type for every `?` makes it the type of `err`; with
        // several, each is converted to the general `Error`.
        let errors = self.try_errors.pop().unwrap();
        let known: Vec<&Ty> = errors.iter().map(|(t, _)| t).filter(|t| !t.is_error()).collect();
        let catch_ty = match (self.hints.catch_types.get(&expr.id), known.first()) {
            (Some(hinted), _) => hinted.clone(),
            (None, Some(first)) if known.iter().all(|t| t == first) => (*first).clone(),
            _ => Ty::ErrorT,
        };
        for (err, span) in &errors {
            self.check_error_conversion(err, &catch_ty, *span);
        }
        self.info.catch_types.insert(expr.id, catch_ty.clone());

        self.scopes.push(HashMap::new());
        let (name, span) = binding;
        if name != "_" {
            self.declare_local(name, *span, Local { ty: catch_ty, kind: LocalKind::MatchBinding });
        }
        let known = (body_ty.has_value() && !body_ty.is_error()).then(|| body_ty.clone());
        let handler_ty = if want_value {
            self.check_value_block(handler, expected.or(known.as_ref()))
        } else {
            self.check_block(handler);
            Ty::Unit
        };
        self.scopes.pop();

        let ty = unify(&body_ty, &handler_ty).unwrap_or_else(|| {
            self.error(Diag::new(
                format!("`try` and `catch` produce different types: `{body_ty}` and `{handler_ty}`"),
                expr.span,
            ));
            Ty::Error
        });
        self.record(expr, if want_value { ty } else { Ty::Unit })
    }

    /// The imported module that `receiver` (of `receiver.f(...)`) names, if any.
    fn module_ref(&self, receiver: &Expr) -> Option<String> {
        match &receiver.kind {
            ExprKind::Ident(name) if self.lookup(name).is_none() && self.imports.contains(name) => Some(name.clone()),
            _ => None,
        }
    }

    fn check_module_call(&mut self, expr: &Expr, module: &str, name: &str, span: Span, args: &[Arg], expected: Option<&Ty>) -> Ty {
        // A module written in Lu (`std/ai`): `ai.model(x)` calls `ai__model`.
        let lu_name = format!("{module}__{name}");
        if module_fn(module, name).is_none() && self.info.fns.contains_key(&lu_name) {
            self.info.lu_module_calls.insert(expr.id, lu_name.clone());
            return self.check_call(expr, &lu_name, span, &[], args, expected);
        }
        let Some(sig) = module_fn(module, name) else {
            for arg in args {
                self.check_value(&arg.expr, None);
            }
            self.error(Diag::new(format!("module `std/{module}` has no function `{name}`"), span));
            return Ty::Error;
        };
        self.check_args(&format!("`{module}.{name}`"), span, &sig.params, &[], args);
        self.info.module_calls.insert(expr.id);
        sig.ret
    }

    fn check_ident(&mut self, expr: &Expr, name: &str) -> Ty {
        let span = expr.span;
        if let Some(local) = self.use_local(name, span) {
            if local.is_borrowed_fn() && !self.allow_reserved && !self.fn_borrow_ok.contains(&expr.id) {
                self.error(
                    Diag::new(format!("`{name}` is a borrowed function: it can only be called or passed to a function parameter"), span)
                        .with_help(format!("to keep it, take it as `own`: `{name}: own {}`", local.ty)),
                );
            }
            return local.ty;
        }
        if let Some(ty) = self.info.consts.get(name) {
            return ty.clone();
        }
        // A named function used as a value.
        if let Some(sig) = self.info.fns.get(name) {
            if sig.type_params.is_empty() {
                let ty = Ty::Fn(sig.params.iter().map(|(_, m, t)| (*m, t.clone())).collect(), Box::new(sig.ret.clone()));
                self.info.fn_refs.insert(expr.id);
                return ty;
            }
            self.error(Diag::new(format!("`{name}` is generic, so it cannot be used as a value"), span)
                .with_help(format!("wrap it in a closure that calls it with the types you need: `fn(x: int) -> int {{ return {name}(x) }}`")));
            return Ty::Error;
        }
        let diag = if BUILTINS.contains(&name) {
            Diag::new(format!("`{name}` is a function; call it with `{name}(...)`"), span)
        } else if self.info.structs.contains_key(name) {
            Diag::new(format!("`{name}` is a type, not a value"), span)
                .with_help(format!("create a value with `{name}{{ ... }}`"))
        } else if self.info.enums.contains_key(name) {
            Diag::new(format!("`{name}` is a type, not a value"), span)
                .with_help(format!("create a value with `{name}.Variant`"))
        } else {
            let diag = Diag::new(format!("`{name}` is not declared"), span);
            if self.imports.contains(name) {
                diag.with_help(format!("`{name}` is a module; call its functions with `{name}.function(...)`"))
            } else if ["fs", "os", "io"].contains(&name) {
                diag.with_help(format!("to use the standard module, add `import \"std/{name}\"`"))
            } else {
                diag
            }
        };
        self.error(diag);
        Ty::Error
    }

    /// `fn(x: int, y) -> int { ... }`. Parameter types and the result missing
    /// from the literal come from the expected function type.
    fn check_closure(&mut self, expr: &Expr, c: &Closure, expected: Option<&Ty>, task: bool) -> Ty {
        let mut mismatch = false;
        let mut expected_fn = match peel(expected).map(|t| self.resolve_vars(t)) {
            Some(Ty::Fn(params, ret)) => Some((params, *ret)),
            _ => None,
        };
        if let Some((params, _)) = &expected_fn {
            if params.len() != c.params.len() {
                let wanted = expected.map(|t| self.resolve_vars(t)).unwrap();
                self.error(Diag::new(
                    format!(
                        "this closure takes {} parameter{}, but `{wanted}` takes {}",
                        c.params.len(),
                        if c.params.len() == 1 { "" } else { "s" },
                        params.len()
                    ),
                    expr.span,
                ));
                expected_fn = None;
                mismatch = true;
            }
        }
        let mut params: Vec<(String, Mode, Ty)> = Vec::new();
        for (i, p) in c.params.iter().enumerate() {
            let (mode, ty) = match (&p.ty, &expected_fn) {
                (Some(t), _) => (p.mode, self.resolve_type(t)),
                (None, Some((wanted, _))) if !wanted[i].1.has_vars() => wanted[i].clone(),
                (None, _) => {
                    self.error(Diag::new(format!("cannot infer the type of the parameter `{}`", p.name), p.span)
                        .with_help(format!("write its type: `fn({}: int)`", p.name)));
                    (Mode::Read, Ty::Error)
                }
            };
            params.push((p.name.clone(), mode, ty));
        }
        let ret = match (&c.ret, &expected_fn) {
            (Some(t), _) => self.resolve_type(t),
            (None, Some((_, ret))) => ret.clone(),
            (None, None) => Ty::Unit,
        };
        let escaping = task || c.escapes.unwrap_or_else(|| !self.nonescaping.contains(&expr.id));
        let task = task.then(|| self.own_scope().map(|_| self.task_scopes.len() - 1));

        // The body is a function of its own: `return`, `?`, `break` and
        // `try` refer to it, not to the enclosing function.
        let saved_ret = std::mem::replace(&mut self.ret, ret.clone());
        let saved_loop = std::mem::replace(&mut self.loop_depth, 0);
        let saved_header = std::mem::replace(&mut self.in_loop_header, false);
        let saved_try = std::mem::replace(&mut self.try_depth, 0);
        let saved_try_errors = std::mem::take(&mut self.try_errors);
        self.closures.push(ClosureCtx { scope_base: self.scopes.len(), escaping, captures: Vec::new(), mutated: HashSet::new(), task });
        self.scopes.push(HashMap::new());
        for ((name, mode, ty), p) in params.iter().zip(&c.params) {
            self.declare_local(name, p.span, Local { ty: ty.clone(), kind: LocalKind::Param(*mode) });
        }
        self.check_block(&c.body);
        self.scopes.pop();
        let ctx = self.closures.pop().unwrap();
        self.ret = saved_ret;
        self.loop_depth = saved_loop;
        self.in_loop_header = saved_header;
        self.try_depth = saved_try;
        self.try_errors = saved_try_errors;

        // A result left open by the context and never returned is nothing.
        if let Ty::Var(_) = self.resolve_vars(&ret) {
            self.unify_types(&ret, &Ty::Unit);
        }
        let ret = self.resolve_vars(&ret);
        let implicit_ok = ret.is_unit_result();
        if ret != Ty::Unit && !implicit_ok && !ret.has_error() && !ret.has_vars() && !block_diverges(&c.body, &self.info) {
            self.error(Diag::new(format!("this closure may finish without returning a `{ret}`"), expr.span)
                .with_help("add a `return` at the end"));
        }
        let ty = Ty::Fn(params.iter().map(|(_, m, t)| (*m, t.clone())).collect(), Box::new(ret.clone()));
        let by_ref: Vec<bool> = ctx
            .captures
            .iter()
            .map(|(name, _)| self.binding_scope(name).is_some_and(|index| ctx.borrows(index, &self.task_scopes)))
            .collect();
        // A task of a `scope`: what it borrows, for the scope's checks.
        if let Some(Some(frame)) = ctx.task {
            let borrowed: HashSet<String> =
                ctx.captures.iter().zip(&by_ref).filter(|(_, r)| **r).map(|((n, _), _)| n.clone()).collect();
            // Calling a borrowed function may modify what its closure borrows.
            let calls_borrowed_fn = |n: &String| {
                self.binding_scope(n).is_some_and(|i| self.scopes[i].get(n).is_some_and(Local::is_borrowed_fn))
            };
            let writes = ctx.mutated.intersection(&borrowed).cloned().chain(borrowed.iter().filter(|n| calls_borrowed_fn(n)).cloned()).collect();
            let in_loop = self.loop_depth > self.task_scopes[frame].loop_depth;
            self.task_scopes[frame].tasks.push(TaskSite { reads: borrowed, writes, in_loop, span: expr.span });
        }
        self.info.closures.insert(
            expr.id,
            ClosureInfo { params, ret, captures: ctx.captures, mutated: ctx.mutated, escaping, task: ctx.task.is_some(), by_ref },
        );
        if mismatch { Ty::Error } else { ty }
    }

    fn check_field(&mut self, base: &Expr, field: &str, field_span: Span) -> Ty {
        let base_ty = self.check_value(base, None);
        match &base_ty {
            Ty::Struct(name, args) => match self.info.structs[name].field(field) {
                Some(ty) => ty.subst(&param_map(&self.info.structs[name].params, args)),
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
            Ty::Enum(name, _) => {
                self.error(
                    Diag::new(format!("enum `{name}` has no fields"), field_span)
                        .with_help("use `match` to read the fields of a variant"),
                );
                Ty::Error
            }
            other => {
                let mut diag = Diag::new(format!("type `{other}` has no fields"), field_span);
                if builtin_method(other, field).is_some() {
                    diag = diag.with_help(format!("`{field}` is a method; call it with `.{field}()`"));
                }
                self.error(diag);
                Ty::Error
            }
        }
    }

    /// `Enum.Variant` (`args` is `None`) or `Enum.Variant(args)`.
    fn check_variant(
        &mut self,
        expr: &Expr,
        base: &Expr,
        variant: &str,
        span: Span,
        args: Option<&Vec<Arg>>,
        expected: Option<&Ty>,
    ) -> Ty {
        let (enum_name, explicit): (&String, &[TypeExpr]) = match &base.kind {
            ExprKind::Ident(name) => (name, &[]),
            ExprKind::TypePath(name, type_args) => (name, type_args),
            _ => unreachable!(),
        };
        let mut info = self.info.enums[enum_name].clone();
        if info.params.is_empty() && !explicit.is_empty() {
            self.error(Diag::new(format!("`{enum_name}` is not generic"), base.span)
                .with_help(format!("write `{enum_name}.{variant}`")));
        }
        // A generic enum: the variant's field types use fresh variables (or the
        // explicit arguments), solved by the arguments and the expected type.
        let mut mapping: Option<HashMap<String, Ty>> = None;
        if !info.params.is_empty() {
            let what = format!("`{enum_name}`");
            let Some(map) = self.start_inst(&what, &info.params, explicit, base.span) else { return Ty::Error };
            let wanted = layers(expected).into_iter().find(|t| matches!(t, Ty::Enum(n, _) if n == enum_name)).cloned();
            if let Some(Ty::Enum(name, expected_args)) = wanted {
                if name == *enum_name {
                    let vars: Vec<Ty> = info.params.iter().map(|p| map[p].clone()).collect();
                    for (var, arg) in vars.iter().zip(expected_args.clone()) {
                        self.unify_types(var, &arg);
                    }
                }
            }
            for v in &mut info.variants {
                for (_, ty) in &mut v.fields {
                    *ty = ty.subst(&map);
                }
            }
            mapping = Some(map);
        }
        let before = self.diags.len();
        let result = self.check_variant_with(expr, enum_name, &info, variant, span, args);
        let Some(map) = mapping else { return result };
        if result.is_error() {
            return Ty::Error;
        }
        let bounds: Vec<(String, Vec<Ty>)> = info.params.iter().map(|p| (p.clone(), Vec::new())).collect();
        let quiet = expected == Some(&Ty::Error) || self.diags.len() > before;
        let inst = self.finish_inst(expr.id, &format!("`{enum_name}`"), &bounds, &map, span, quiet);
        Ty::Enum(enum_name.clone(), inst)
    }

    fn check_variant_with(&mut self, expr: &Expr, enum_name: &String, info: &EnumInfo, variant: &str, span: Span, args: Option<&Vec<Arg>>) -> Ty {
        let Some((index, v)) = info.variant(variant) else {
            if let Some(args) = args {
                for arg in args {
                    self.check_value(&arg.expr, None);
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
                    for arg in args {
                        self.check_value(&arg.expr, None);
                    }
                } else {
                    let params: Vec<(String, Mode, Ty)> =
                        v.fields.iter().map(|(n, t)| (n.clone(), Mode::Own, t.clone())).collect();
                    self.check_args(&format!("{enum_name}.{variant}"), span, &params, &[], args);
                }
            }
        }
        self.info.variant_refs.insert(expr.id, (enum_name.clone(), index));
        Ty::Enum(enum_name.clone(), Vec::new())
    }

    fn check_binary(&mut self, op: BinOp, left: &Expr, right: &Expr) -> Ty {
        if op == BinOp::Coalesce {
            return self.check_coalesce(left, right);
        }
        // One side can type the other: `o == none`, `f == Flag.A`, `Flag.A == f`.
        let typed_by = |t: &Ty| (matches!(t, Ty::Optional(_)) || matches!(t, Ty::Enum(_, args) if !args.is_empty())).then(|| t.clone());
        let (l, r) = if self.needs_context(left) && !self.needs_context(right) {
            let r = self.check_value(right, None);
            let l = self.check_value(left, typed_by(&r).as_ref());
            (l, r)
        } else {
            let l = self.check_value(left, None);
            let r = self.check_value(right, typed_by(&l).as_ref());
            (l, r)
        };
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
                    Ty::Enum(name, _) if self.info.enums[name].is_plain() => {}
                    Ty::Param(p) if self.satisfies(&l, "Eq") => {
                        let _ = p;
                    }
                    Ty::Param(p) => self.error(
                        Diag::new(format!("values of type `{p}` cannot be compared with `{}`", op.symbol()), left.span.to(right.span))
                            .with_help(format!("add a bound to the type parameter: `{p}: Eq`")),
                    ),
                    Ty::Enum(name, _) => self.error(
                        Diag::new(format!("values of enum `{name}` cannot be compared with `{}`", op.symbol()), left.span.to(right.span))
                            .with_help("only enums without fields support `==`; use `match` instead"),
                    ),
                    Ty::Optional(_) => self.error(
                        Diag::new(format!("optional values cannot be compared with `{}`", op.symbol()), left.span.to(right.span))
                            .with_help("use `is_some()`, `is_none()` or `if let`"),
                    ),
                    _ => mismatch(self),
                }
                Ty::Bool
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                if let (Ty::Param(p), true) = (&l, l == r) {
                    if !self.satisfies(&l, "Ordered") {
                        self.error(
                            Diag::new(format!("values of type `{p}` cannot be ordered with `{}`", op.symbol()), left.span.to(right.span))
                                .with_help(format!("add a bound to the type parameter: `{p}: Ordered`")),
                        );
                    }
                } else if l != Ty::Int || r != Ty::Int {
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
            BinOp::Coalesce => unreachable!(),
        }
    }

    /// `a ?? b`: `a` is a `?T`; `b` is a `T` (result `T`) or a `?T` (result `?T`).
    fn check_coalesce(&mut self, left: &Expr, right: &Expr) -> Ty {
        let l = self.check_value(left, None);
        let inner = match l {
            Ty::Optional(inner) => *inner,
            Ty::Error => {
                self.check_value(right, None);
                return Ty::Error;
            }
            other => {
                self.check_value(right, None);
                self.error(Diag::new(format!("the left side of `??` must be optional, found `{other}`"), left.span));
                return Ty::Error;
            }
        };
        let r = self.check_value(right, Some(&inner));
        match &r {
            _ if r.fits(&inner) => inner,
            Ty::Never => inner, // `opt ?? panic("...")`
            Ty::Optional(r_inner) if r_inner.fits(&inner) => Ty::Optional(Box::new(inner)),
            _ => {
                self.error(Diag::new(format!("expected `{inner}` or `?{inner}` after `??`, found `{r}`"), right.span));
                Ty::Error
            }
        }
    }

    fn check_call(
        &mut self,
        expr: &Expr,
        callee: &str,
        callee_span: Span,
        type_args: &[TypeExpr],
        args: &[Arg],
        expected: Option<&Ty>,
    ) -> Ty {
        // Capability frames, around calls of limited functions (see `tools`).
        if callee == "ai__caps_push" || callee == "ai__caps_pop" {
            let params = if callee == "ai__caps_push" {
                vec![("function".to_string(), Mode::Read, Ty::Str), ("caps".to_string(), Mode::Read, Ty::List(Box::new(Ty::Str)))]
            } else {
                Vec::new()
            };
            self.check_args(&format!("`{callee}`"), callee_span, &params, &[], args);
            return Ty::Unit;
        }
        if let Some(op) = JsonOp::from_name(callee) {
            if self.lookup(callee).is_none() && !self.info.fns.contains_key(callee) {
                return self.check_json(expr, op, callee, callee_span, type_args, args, expected);
            }
        }
        if BUILTINS.contains(&callee) {
            if !type_args.is_empty() {
                self.error(Diag::new(format!("`{callee}` is not generic"), callee_span));
            }
            return self.check_builtin(callee, callee_span, args);
        }
        // `Mutex(value)`, `Shared(value)`, `Atomic(n)`.
        if let Some(handle @ (Handle::Mutex | Handle::Shared | Handle::Atomic)) = Handle::from_name(callee) {
            if self.lookup(callee).is_none() && !self.info.fns.contains_key(callee) {
                return self.check_handle_new(handle, callee_span, type_args, args, expected);
            }
        }
        // A variable holding a function value.
        if let Some(Local { ty: ty @ (Ty::Fn(..) | Ty::Error), .. }) = self.lookup(callee).cloned() {
            self.use_local(callee, callee_span);
            if !type_args.is_empty() {
                self.error(Diag::new(format!("`{callee}` is a function value, so it takes no type arguments"), callee_span));
            }
            let Ty::Fn(params, ret) = ty.clone() else {
                for arg in args {
                    self.check_value(&arg.expr, None);
                }
                return Ty::Error;
            };
            let params: Vec<(String, Mode, Ty)> =
                params.iter().enumerate().map(|(i, (m, t))| ((i + 1).to_string(), *m, t.clone())).collect();
            // Which function runs is only known at run time: it may keep what
            // it is given, so closures passed to it escape.
            self.check_args(&format!("`{callee}`"), callee_span, &params, &[], args);
            let operands: Vec<(bool, &Expr)> = args.iter().map(|a| (a.mut_mark, &a.expr)).collect();
            self.check_exclusivity(&operands);
            self.info.fn_calls.insert(expr.id, ty);
            return *ret;
        }
        let Some(sig) = self.info.fns.get(callee).cloned() else {
            for arg in args {
                self.check_value(&arg.expr, None);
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
        // A guard the compiler adds around a function with `uses` is shown as the function.
        let what = format!("`{}`", callee.strip_suffix("__guard").unwrap_or(callee));
        if sig.type_params.is_empty() {
            if !type_args.is_empty() {
                self.error(Diag::new(format!("`{callee}` is not generic"), callee_span)
                    .with_help(format!("call it as `{callee}(...)`")));
            }
            self.check_args(&what, callee_span, &sig.params, &fn_borrows(&sig.params), args);
            let operands: Vec<(bool, &Expr)> = args.iter().map(|a| (a.mut_mark, &a.expr)).collect();
            self.check_exclusivity(&operands);
            return sig.ret;
        }
        // A generic function: solve its type arguments from the arguments,
        // then from the expected type.
        let names: Vec<String> = sig.type_params.iter().map(|(n, _)| n.clone()).collect();
        let Some(map) = self.start_inst(&what, &names, type_args, callee_span) else {
            for arg in args {
                self.check_value(&arg.expr, None);
            }
            return Ty::Error;
        };
        let params: Vec<(String, Mode, Ty)> = sig.params.iter().map(|(n, m, t)| (n.clone(), *m, t.subst(&map))).collect();
        let ret = sig.ret.subst(&map);
        // A constructed result type (`Stack[T]`, `[]T`) is solved from the
        // expected type first; a bare `T` waits for the arguments, so that
        // `let x: ?int = max(1, 2)` gives `T = int`.
        if !matches!(sig.ret, Ty::Param(_)) {
            self.unify_expected(&ret, expected);
        }
        let before = self.diags.len();
        // Whether a parameter borrows a function depends on its declared type:
        // a `T` may keep its argument, even when `T` turns out to be a function.
        self.check_args(&what, callee_span, &params, &fn_borrows(&sig.params), args);
        self.unify_expected(&ret, expected);
        let quiet = expected == Some(&Ty::Error) || self.diags.len() > before;
        let inst = self.finish_inst(expr.id, &what, &sig.type_params, &map, callee_span, quiet);
        let operands: Vec<(bool, &Expr)> = args.iter().map(|a| (a.mut_mark, &a.expr)).collect();
        self.check_exclusivity(&operands);
        sig.ret.subst(&param_map(&names, &inst))
    }

    fn check_method_call(&mut self, expr: &Expr, receiver: &Expr, method: &str, span: Span, args: &[Arg]) -> Ty {
        let recv_ty = self.check_value(receiver, None);
        if recv_ty.is_error() {
            for arg in args {
                self.check_value(&arg.expr, None);
            }
            return Ty::Error;
        }
        // `xs.map(f)` and `m.with(f)`: the result type comes from `f`.
        let mapped = match (&recv_ty, method) {
            (Ty::List(item), "map") => Some(((**item).clone(), Mode::Read)),
            (Ty::Handle(Handle::Mutex, value), "with") => Some(((**value).clone(), Mode::Mut)),
            (Ty::Handle(Handle::Shared, value), "with") => Some(((**value).clone(), Mode::Read)),
            _ => None,
        };
        let found = match &mapped {
            Some((item, mode)) => {
                let result = self.fresh_var();
                let f = Ty::Fn(vec![(*mode, item.clone())], Box::new(result.clone()));
                let ret = if method == "map" { Ty::List(Box::new(result)) } else { result };
                Some(MethodSig {
                    recv_mode: Mode::Read,
                    sig: FnSig { type_params: Vec::new(), params: vec![("f".to_string(), Mode::Read, f)], ret },
                })
            }
            None => self.method_sig(&recv_ty, method),
        };
        // `handler.on_event(e)`: a struct field holding a function value.
        let field_fn = match (&found, &recv_ty) {
            (None, Ty::Struct(name, targs)) => {
                let info = &self.info.structs[name];
                match info.field(method).map(|t| t.subst(&param_map(&info.params, targs))) {
                    Some(Ty::Fn(params, ret)) => Some((params, *ret)),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some((params, ret)) = field_fn {
            let params: Vec<(String, Mode, Ty)> =
                params.iter().enumerate().map(|(i, (m, t))| ((i + 1).to_string(), *m, t.clone())).collect();
            self.check_args(&format!("`{recv_ty}.{method}`"), span, &params, &[], args);
            let mut operands: Vec<(bool, &Expr)> = vec![(false, receiver)];
            operands.extend(args.iter().map(|a| (a.mut_mark, &a.expr)));
            self.check_exclusivity(&operands);
            self.info.field_calls.insert(expr.id);
            return ret;
        }
        let Some(m) = found else {
            for arg in args {
                self.check_value(&arg.expr, None);
            }
            let is_field = recv_ty
                .type_name()
                .and_then(|n| self.info.structs.get(n))
                .is_some_and(|s| s.field(method).is_some());
            let mut diag = Diag::new(format!("type `{recv_ty}` has no method `{method}`"), span);
            if let Ty::Param(p) = &recv_ty {
                diag = diag.with_help(format!("the bounds of `{p}` do not declare `{method}`; add an interface that has it: `{p}: SomeInterface`"));
            }
            if is_field {
                diag = diag.with_help(format!("`{method}` is a field; read it with `.{method}` without parentheses"));
            }
            self.error(diag);
            return Ty::Error;
        };
        self.info.arg_modes.insert(receiver.id, m.recv_mode);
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
        let borrows = if mapped.is_some() { vec![true] } else { self.method_fn_borrows(&recv_ty, method, &m) };
        self.check_args(&format!("`{recv_ty}.{method}`"), span, &m.sig.params, &borrows, args);
        let mut operands: Vec<(bool, &Expr)> = vec![(m.recv_mode == Mode::Mut, receiver)];
        operands.extend(args.iter().map(|a| (a.mut_mark, &a.expr)));
        // Two-phase borrow: the arguments are evaluated before the method takes
        // its receiver mutably, so they may read it (`m.set(k, m.get(k) ?? 0)`).
        self.check_exclusivity_with(&operands, true);
        if mapped.is_some() && method == "with" {
            let ret = self.resolve_vars(&m.sig.ret);
            if ret.has_vars() {
                self.error(Diag::new("cannot infer what the function passed to `with` returns", span)
                    .with_help("write its result type: `fn(v) -> int { ... }`"));
                return Ty::Error;
            }
            return ret;
        }
        if mapped.is_some() {
            let ret = self.resolve_vars(&m.sig.ret);
            if ret == Ty::List(Box::new(Ty::Unit)) {
                self.error(Diag::new("the function passed to `map` must return a value", span));
                return Ty::Error;
            }
            if ret.has_vars() {
                self.error(Diag::new("cannot infer what the function passed to `map` returns", span)
                    .with_help("write its result type: `fn(x) -> int { ... }`"));
                return Ty::Error;
            }
            return ret;
        }
        m.sig.ret
    }

    /// Which parameters of a method borrow a function, from the method as
    /// declared (before the receiver's type arguments are substituted).
    fn method_fn_borrows(&self, recv_ty: &Ty, method: &str, m: &MethodSig) -> Vec<bool> {
        let iface_sig = |name: &str| {
            self.info.interfaces.get(name).and_then(|i| i.methods.iter().find(|(n, _)| n == method)).map(|(_, s)| s)
        };
        let declared = match recv_ty {
            Ty::Struct(name, _) | Ty::Enum(name, _) => self.info.methods.get(&(name.clone(), method.to_string())),
            Ty::Iface(name, _) => iface_sig(name),
            Ty::Param(p) => self.param_bounds(p).iter().find_map(|b| match b {
                Ty::Iface(name, _) => iface_sig(name),
                _ => None,
            }),
            _ => None,
        };
        fn_borrows(&declared.unwrap_or(m).sig.params)
    }

    /// Checks argument count, types and `mut` markers against `params`.
    /// `borrows[i]` says whether parameter `i` borrows a function (see `fn_borrows`).
    fn check_args(&mut self, callee: &str, span: Span, params: &[(String, Mode, Ty)], borrows: &[bool], args: &[Arg]) {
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
        // Arguments typed by their context (`[]`, `none`...) go last, once the
        // others have solved the generic parameters they depend on.
        let order: Vec<usize> = (0..args.len())
            .filter(|&i| !self.needs_context(&args[i].expr))
            .chain((0..args.len()).filter(|&i| self.needs_context(&args[i].expr)))
            .collect();
        for i in order {
            let arg = &args[i];
            let Some((pname, mode, pty)) = params.get(i) else {
                self.check_value(&arg.expr, None);
                continue;
            };
            self.info.arg_modes.insert(arg.expr.id, *mode);
            let pty = self.resolve_vars(pty);
            let is_closure = matches!(arg.expr.kind, ExprKind::Closure(_));
            // A function passed directly to a function-typed parameter is only
            // borrowed for the call.
            if borrows.get(i).copied().unwrap_or(false) {
                if is_closure {
                    self.nonescaping.insert(arg.expr.id);
                } else if matches!(arg.expr.kind, ExprKind::Ident(_)) {
                    self.fn_borrow_ok.insert(arg.expr.id);
                }
            }
            if pty.has_vars() {
                // A generic parameter still unsolved: the argument's type solves it.
                // A closure takes what is already known (its parameter types).
                let hint = if is_closure { Some(&pty) } else { None };
                let ty = self.check_value(&arg.expr, hint);
                if !self.unify_value(&pty, &ty) {
                    let shown = self.resolve_vars(&pty);
                    self.error(Diag::new(format!("expected `{shown}`, found `{ty}`"), arg.expr.span));
                }
            } else if *mode == Mode::Mut {
                // No coercion: a `mut` argument must already have the parameter's exact type.
                let ty = self.check_value(&arg.expr, None);
                self.expect_type(&ty, &pty, arg.expr.span);
            } else {
                self.check_against(&arg.expr, &pty);
            }
            match (mode, arg.mut_mark) {
                (Mode::Mut, false) => self.error(
                    Diag::new(format!("parameter {} of {callee} is `mut`", show_param(pname)), arg.expr.span)
                        .with_help("mark the argument: `mut x`"),
                ),
                (Mode::Mut, true) => {
                    if let Err(diag) = self.check_place(&arg.expr) {
                        self.error(diag);
                    }
                }
                (_, true) => self.error(
                    Diag::new(format!("parameter {} of {callee} is not `mut`", show_param(pname)), arg.expr.span)
                        .with_help("remove `mut` from the argument"),
                ),
                _ => {}
            }
        }
    }

    /// A place borrowed with `mut` cannot be used by any other operand.
    /// Disjoint fields are fine: `swap(mut p.x, mut p.y)`.
    fn check_exclusivity(&mut self, operands: &[(bool, &Expr)]) {
        self.check_exclusivity_with(operands, false);
    }

    /// With `two_phase`, the first operand (a receiver) may be read by the others.
    fn check_exclusivity_with(&mut self, operands: &[(bool, &Expr)], two_phase: bool) {
        // Closures that do not escape borrow what they use for the whole call:
        // one that modifies a variable conflicts with any other closure using it.
        for (i, (_, a)) in operands.iter().enumerate() {
            for (_, b) in &operands[i + 1..] {
                let conflict = [(a, b), (b, a)].into_iter().find_map(|(x, y)| {
                    let modified = &self.info.closures.get(&x.id).filter(|c| !c.escaping)?.mutated;
                    let mut names: Vec<&String> = modified.iter().filter(|n| mentions(y, n)).collect();
                    names.sort();
                    names.first().map(|n| n.to_string())
                });
                if let (Some(name), ExprKind::Closure(_), ExprKind::Closure(_)) = (conflict, &a.kind, &b.kind) {
                    self.error(Diag::new(format!("`{name}` is modified by one closure argument and also used by another"), b.span));
                }
            }
        }
        for (i, (is_mut, expr)) in operands.iter().enumerate() {
            let Some(path) = place_path(expr) else { continue };
            for (j, (other_mut, other)) in operands.iter().enumerate() {
                if i == j {
                    continue;
                }
                let message = if *is_mut {
                    let conflict = if *other_mut {
                        // Report each pair of `mut` operands once.
                        j > i && place_path(other).is_some_and(|q| overlaps(&path, &q))
                    } else if two_phase && i == 0 {
                        // The arguments may read the receiver, but not modify it.
                        self.may_mutate(other, &path)
                    } else {
                        reads_overlap(other, &path)
                    };
                    conflict.then(|| format!("`{}` is borrowed with `mut` and also used by another argument", show_path(&path)))
                } else {
                    // A read borrow conflicts with an argument that modifies the same place.
                    (!*other_mut && self.may_mutate(other, &path))
                        .then(|| format!("`{}` is borrowed and also modified by another argument", show_path(&path)))
                };
                if let Some(message) = message {
                    self.error(Diag::new(message, other.span));
                }
            }
        }
    }

    /// Whether evaluating `expr` may modify a place overlapping `path`: through
    /// a `mut` argument, a method with a `mut` receiver, or (conservatively)
    /// any block that mentions the root variable.
    fn may_mutate(&self, expr: &Expr, path: &[&str]) -> bool {
        let touches = |e: &Expr| place_path(e).is_some_and(|p| overlaps(&p, path));
        match &expr.kind {
            ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::None | ExprKind::Ident(_) | ExprKind::TypePath(..) => false,
            ExprKind::Str(segments) => segments.iter().any(|s| match s {
                StrSegment::Expr(e) => self.may_mutate(e, path),
                StrSegment::Text(_) => false,
            }),
            ExprKind::List(items) => items.iter().any(|e| self.may_mutate(e, path)),
            ExprKind::Map(entries) => entries.iter().any(|(k, v)| self.may_mutate(k, path) || self.may_mutate(v, path)),
            ExprKind::Unary(_, e) | ExprKind::Field(e, ..) | ExprKind::Propagate(e) => self.may_mutate(e, path),
            ExprKind::Index(base, index) => self.may_mutate(base, path) || self.may_mutate(index, path),
            ExprKind::Binary(_, l, r) => self.may_mutate(l, path) || self.may_mutate(r, path),
            ExprKind::StructLit { fields, .. } => fields.iter().any(|f| self.may_mutate(&f.value, path)),
            ExprKind::Call { args, .. } => {
                args.iter().any(|a| (a.mut_mark && touches(&a.expr)) || self.may_mutate(&a.expr, path))
            }
            ExprKind::MethodCall { receiver, method, args, .. } => {
                let recv_ty = self.info.ty(receiver);
                let mode = recv_ty
                    .type_name()
                    .and_then(|n| self.info.methods.get(&(n.to_string(), method.clone())))
                    .cloned()
                    .or_else(|| builtin_method(recv_ty, method))
                    .map(|m| m.recv_mode);
                let mutates_receiver = mode == Some(Mode::Mut) && !self.info.module_calls.contains(&expr.id);
                (mutates_receiver && touches(receiver))
                    || self.may_mutate(receiver, path)
                    || args.iter().any(|a| (a.mut_mark && touches(&a.expr)) || self.may_mutate(&a.expr, path))
            }
            ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Or { .. } | ExprKind::TryCatch { .. } => {
                mentions(expr, path[0])
            }
            // A closure that does not escape runs during the call, with its captures borrowed.
            ExprKind::Closure(_) => self.info.closures.get(&expr.id).is_some_and(|c| !c.escaping && c.mutated.contains(path[0])),
            ExprKind::Spawn(_)
            | ExprKind::ChanNew { .. }
            | ExprKind::Send { .. }
            | ExprKind::Recv(_)
            | ExprKind::Select(_)
            | ExprKind::Scope(_) => mentions(expr, path[0]),
        }
    }

    fn check_builtin(&mut self, callee: &str, span: Span, args: &[Arg]) -> Ty {
        let ret = match callee {
            "print" => Ty::Unit,
            "panic" => Ty::Never,
            "error" => Ty::ErrorT,
            _ => Ty::Str,
        };
        for arg in args {
            if arg.mut_mark {
                self.error(Diag::new(format!("`{callee}` does not take `mut` arguments"), arg.expr.span));
            }
        }
        if args.len() != 1 {
            self.error(Diag::new(format!("`{callee}` takes 1 argument, but {} were given", args.len()), span));
            for arg in args {
                self.check_value(&arg.expr, None);
            }
            return ret;
        }
        let arg = &args[0].expr;
        match callee {
            "print" => {
                let ty = self.check_value(arg, None);
                if !matches!(ty, Ty::Int | Ty::Bool | Ty::Str | Ty::Error) {
                    self.error(Diag::new(format!("cannot print a value of type `{ty}`"), arg.span)
                        .with_help("print its parts, e.g. `print(\"{p.x}\")`"));
                }
            }
            "panic" | "error" => {
                self.check_against(arg, &Ty::Str);
            }
            _ => {
                self.check_against(arg, &Ty::Int);
            }
        }
        ret
    }

    fn check_struct_lit(&mut self, expr: &Expr, name: &str, type_args: &[TypeExpr], fields: &[FieldInit], expected: Option<&Ty>) -> Ty {
        let span = expr.span;
        let Some(mut info) = self.info.structs.get(name).cloned() else {
            for f in fields {
                self.check_value(&f.value, None);
            }
            let diag = if self.info.interfaces.contains_key(name) {
                Diag::new(format!("`{name}` is an interface, not a struct"), span)
                    .with_help(format!("create a value of a struct or enum that has the methods of `{name}`"))
            } else if self.info.enums.contains_key(name) {
                Diag::new(format!("`{name}` is an enum, not a struct"), span)
                    .with_help(format!("create a value with `{name}.Variant(...)`"))
            } else {
                Diag::new(format!("unknown struct `{name}`"), span)
            };
            self.error(diag);
            return Ty::Error;
        };
        if info.params.is_empty() && !type_args.is_empty() {
            self.error(Diag::new(format!("`{name}` is not generic"), span)
                .with_help(format!("write `{name}{{ ... }}`")));
        }
        // A generic struct: field types use fresh variables (or the explicit
        // arguments), solved first by the expected type, then by the fields.
        let what = format!("`{name}`");
        let mut mapping: Option<HashMap<String, Ty>> = None;
        if !info.params.is_empty() {
            let Some(map) = self.start_inst(&what, &info.params, type_args, span) else { return Ty::Error };
            let wanted = layers(expected).into_iter().find(|t| matches!(t, Ty::Struct(n, _) if n == name)).cloned();
            if let Some(Ty::Struct(expected_name, expected_args)) = wanted {
                if expected_name == name {
                    let vars: Vec<Ty> = info.params.iter().map(|p| map[p].clone()).collect();
                    for (var, arg) in vars.iter().zip(expected_args.clone()) {
                        self.unify_types(var, &arg);
                    }
                }
            }
            for (_, ty) in &mut info.fields {
                *ty = ty.subst(&map);
            }
            mapping = Some(map);
        }
        let before = self.diags.len();
        let mut seen = HashSet::new();
        let ordered: Vec<&FieldInit> = fields
            .iter()
            .filter(|f| !self.needs_context(&f.value))
            .chain(fields.iter().filter(|f| self.needs_context(&f.value)))
            .collect();
        for f in ordered {
            let expected = info.field(&f.name).map(|t| self.resolve_vars(t));
            if let Some(pty) = expected.as_ref().filter(|t| t.has_vars()) {
                let ty = self.check_value(&f.value, None);
                if !self.unify_value(pty, &ty) {
                    let shown = self.resolve_vars(pty);
                    self.error(Diag::new(format!("expected `{shown}`, found `{ty}`"), f.value.span));
                }
                if !seen.insert(f.name.clone()) {
                    self.error(Diag::new(format!("field `{}` is set more than once", f.name), f.span));
                }
                continue;
            }
            match &expected {
                Some(expected) => {
                    self.check_against(&f.value, expected);
                }
                None => {
                    self.check_value(&f.value, None);
                }
            }
            if !seen.insert(f.name.clone()) {
                self.error(Diag::new(format!("field `{}` is set more than once", f.name), f.span));
                continue;
            }
            if expected.is_none() {
                self.error(Diag::new(format!("struct `{name}` has no field `{}`", f.name), f.span));
            }
        }
        let args = match &mapping {
            Some(map) => {
                let bounds: Vec<(String, Vec<Ty>)> = info.params.iter().map(|p| (p.clone(), Vec::new())).collect();
                let quiet = expected == Some(&Ty::Error) || self.diags.len() > before;
                self.finish_inst(expr.id, &what, &bounds, map, span, quiet)
            }
            None => Vec::new(),
        };
        for (field, ty) in &info.fields {
            let ty = self.resolve_vars(ty);
            if !seen.contains(field) && !ty.has_vars() && !self.has_zero(&ty) {
                self.error(Diag::new(
                    format!("field `{field}` must be set: type `{ty}` has no zero value"),
                    span,
                ));
            }
        }
        Ty::Struct(name.to_string(), args)
    }

    /// Checks the `then` block of an `if`, with the `if let` binding in scope.
    fn check_then(&mut self, binding: &Option<(String, Span)>, bound: &Ty, then: &Block, value: Option<Option<&Ty>>) -> Ty {
        self.scopes.push(HashMap::new());
        if let Some((name, span)) = binding {
            if name != "_" {
                self.declare_local(name, *span, Local { ty: bound.clone(), kind: LocalKind::MatchBinding });
            }
        }
        let ty = match value {
            Some(expected) => self.check_value_block(then, expected),
            None => {
                self.check_block(then);
                Ty::Unit
            }
        };
        self.scopes.pop();
        ty
    }

    /// Checks the condition of an `if`; returns the type bound by `if let`.
    fn check_condition(&mut self, binding: &Option<(String, Span)>, cond: &Expr) -> Ty {
        if binding.is_none() {
            self.check_against(cond, &Ty::Bool);
            return Ty::Error;
        }
        match self.check_value(cond, None) {
            Ty::Optional(inner) => *inner,
            Ty::Error => Ty::Error,
            other => {
                self.error(Diag::new(format!("`if let` needs an optional value, found `{other}`"), cond.span)
                    .with_help("use a plain `if` for booleans"));
                Ty::Error
            }
        }
    }

    /// Checks an `if`. As a value, it needs an `else` and matching branch types.
    fn check_if(&mut self, expr: &Expr, want_value: bool, expected: Option<&Ty>) -> Ty {
        let ExprKind::If { binding, cond, then, otherwise } = &expr.kind else { unreachable!() };
        let bound = self.check_condition(binding, cond);

        if !want_value {
            self.check_then(binding, &bound, then, None);
            match otherwise.as_deref() {
                Some(Else::Block(b)) => self.check_block(b),
                Some(Else::If(e)) => {
                    self.check_if(e, false, None);
                }
                None => {}
            }
            return self.record(expr, Ty::Unit);
        }

        let then_ty = self.check_then(binding, &bound, then, Some(expected));
        // Without a type from the context, the `then` branch types the `else` (`[]`, `none`).
        let then_known = (then_ty.has_value() && !then_ty.is_error()).then(|| then_ty.clone());
        let expected = expected.or(then_known.as_ref());
        let else_ty = match otherwise.as_deref() {
            Some(Else::Block(b)) => self.check_value_block(b, expected),
            Some(Else::If(e)) => self.check_value(e, expected),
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
    fn check_match(&mut self, expr: &Expr, want_value: bool, expected: Option<&Ty>) -> Ty {
        let ExprKind::Match { scrutinee, arms } = &expr.kind else { unreachable!() };
        let scrut_ty = self.check_value(scrutinee, None);
        // For a generic enum, the variant field types are those of this instantiation.
        let enum_info = match &scrut_ty {
            Ty::Enum(name, args) => {
                let mut info = self.info.enums[name].clone();
                let map = param_map(&info.params, args);
                for v in &mut info.variants {
                    for (_, ty) in &mut v.fields {
                        *ty = ty.subst(&map);
                    }
                }
                Some(info)
            }
            _ => None,
        };
        let matchable = matches!(scrut_ty, Ty::Int | Ty::Bool | Ty::Str | Ty::Enum(..) | Ty::Error);
        if !matchable {
            let mut diag = Diag::new(format!("cannot match on a value of type `{scrut_ty}`"), scrutinee.span)
                .with_help("`match` works on enums, `int`, `bool` and `str`");
            if matches!(scrut_ty, Ty::Optional(_)) {
                diag = diag.with_help("use `if let value = optional { ... } else { ... }`");
            }
            self.error(diag);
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

            // Without a type from the context, earlier arms type later ones (`[]`, `none`).
            let arm_expected: Option<Ty> = expected
                .cloned()
                .or_else(|| result.clone().filter(|t| t.has_value() && !t.is_error()));
            let arm_ty = match (&arm.body, want_value) {
                (ArmBody::Expr(e), true) => self.check_value(e, arm_expected.as_ref()),
                (ArmBody::Block(b), true) => self.check_value_block(b, arm_expected.as_ref()),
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
                    self.declare_local(name, pattern.span, Local { ty: scrut_ty.clone(), kind: LocalKind::MatchBinding });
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

fn declared_span(c: &ConstDecl) -> Span {
    c.ty.as_ref().map(|t| t.span).unwrap_or(c.name_span)
}

// ------------------------------------------------------------- free helpers

/// The path of a place: `p.pos.x` is `["p", "pos", "x"]`; an index is `[]`.
fn place_path(expr: &Expr) -> Option<Vec<&str>> {
    match &expr.kind {
        ExprKind::Ident(name) => Some(vec![name.as_str()]),
        ExprKind::Field(base, field, _) => {
            let mut path = place_path(base)?;
            path.push(field);
            Some(path)
        }
        ExprKind::Index(base, _) => {
            let mut path = place_path(base)?;
            path.push("[]");
            Some(path)
        }
        _ => None,
    }
}

/// A place path for messages: `bags[_].items`.
fn show_path(path: &[&str]) -> String {
    let mut out = String::new();
    for (i, part) in path.iter().enumerate() {
        if *part == "[]" {
            out.push_str("[_]");
        } else {
            if i > 0 {
                out.push('.');
            }
            out.push_str(part);
        }
    }
    out
}

/// Two places overlap when one is a prefix of the other (`p` and `p.x`).
fn overlaps(a: &[&str], b: &[&str]) -> bool {
    a.iter().zip(b).all(|(x, y)| x == y)
}

/// Whether `expr` reads any place that overlaps `path`.
fn reads_overlap(expr: &Expr, path: &[&str]) -> bool {
    if let Some(place) = place_path(expr) {
        if overlaps(&place, path) {
            return true;
        }
    }
    match &expr.kind {
        ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::None | ExprKind::Ident(_) | ExprKind::TypePath(..) => false,
        ExprKind::Field(base, ..) | ExprKind::Unary(_, base) => reads_overlap(base, path),
        ExprKind::Index(base, index) => reads_overlap(base, path) || reads_overlap(index, path),
        ExprKind::Binary(_, l, r) => reads_overlap(l, path) || reads_overlap(r, path),
        ExprKind::List(items) => items.iter().any(|e| reads_overlap(e, path)),
        ExprKind::Call { args, .. } => args.iter().any(|a| reads_overlap(&a.expr, path)),
        ExprKind::MethodCall { receiver, args, .. } => {
            reads_overlap(receiver, path) || args.iter().any(|a| reads_overlap(&a.expr, path))
        }
        ExprKind::StructLit { fields, .. } => fields.iter().any(|f| reads_overlap(&f.value, path)),
        ExprKind::Str(segments) => segments.iter().any(|s| match s {
            StrSegment::Expr(e) => reads_overlap(e, path),
            StrSegment::Text(_) => false,
        }),
        ExprKind::Map(entries) => entries.iter().any(|(k, v)| reads_overlap(k, path) || reads_overlap(v, path)),
        ExprKind::Propagate(inner) => reads_overlap(inner, path),
        // Conservative: any mention of the root variable counts.
        ExprKind::If { .. }
        | ExprKind::Match { .. }
        | ExprKind::Or { .. }
        | ExprKind::TryCatch { .. }
        | ExprKind::Closure(_)
        | ExprKind::Spawn(_)
        | ExprKind::ChanNew { .. }
        | ExprKind::Send { .. }
        | ExprKind::Recv(_)
        | ExprKind::Select(_)
        | ExprKind::Scope(_) => mentions(expr, path[0]),
    }
}

/// Whether `expr` refers to the variable `name` anywhere.
fn mentions(expr: &Expr, name: &str) -> bool {
    match &expr.kind {
        ExprKind::Map(entries) => entries.iter().any(|(k, v)| mentions(k, name) || mentions(v, name)),
        ExprKind::Propagate(inner) => mentions(inner, name),
        ExprKind::Or { value, binding, handler } => {
            let shadowed = binding.as_ref().is_some_and(|(b, _)| b == name);
            mentions(value, name)
                || match handler {
                    OrHandler::Value(fallback) => mentions(fallback, name),
                    OrHandler::Block(block) => !shadowed && block_mentions(block, name),
                }
        }
        ExprKind::TryCatch { body, binding, handler } => {
            block_mentions(body, name) || (binding.0 != name && block_mentions(handler, name))
        }
        ExprKind::Ident(n) => n == name,
        ExprKind::Closure(c) => !c.params.iter().any(|p| p.name == name) && block_mentions(&c.body, name),
        ExprKind::Spawn(c) => block_mentions(&c.body, name),
        ExprKind::Scope(b) => block_mentions(b, name),
        ExprKind::ChanNew { cap, .. } => cap.as_ref().is_some_and(|c| mentions(c, name)),
        ExprKind::Send { chan, value } => mentions(chan, name) || mentions(value, name),
        ExprKind::Recv(chan) => mentions(chan, name),
        ExprKind::Select(arms) => arms.iter().any(|arm| {
            let (head, shadowed) = match &arm.kind {
                SelectKind::Recv { binding, chan } => (mentions(chan, name), binding.as_ref().is_some_and(|(b, _)| b == name)),
                SelectKind::Send { chan, value } => (mentions(chan, name) || mentions(value, name), false),
                SelectKind::After(ms) => (mentions(ms, name), false),
            };
            head || (!shadowed
                && match &arm.body {
                    ArmBody::Expr(e) => mentions(e, name),
                    ArmBody::Block(b) => block_mentions(b, name),
                })
        }),
        ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::None | ExprKind::TypePath(..) => false,
        ExprKind::Str(segments) => segments.iter().any(|s| match s {
            StrSegment::Expr(e) => mentions(e, name),
            StrSegment::Text(_) => false,
        }),
        ExprKind::List(items) => items.iter().any(|e| mentions(e, name)),
        ExprKind::Unary(_, e) | ExprKind::Field(e, ..) => mentions(e, name),
        ExprKind::Index(base, index) => mentions(base, name) || mentions(index, name),
        ExprKind::Binary(_, l, r) => mentions(l, name) || mentions(r, name),
        ExprKind::Call { args, .. } => args.iter().any(|a| mentions(&a.expr, name)),
        ExprKind::MethodCall { receiver, args, .. } => {
            mentions(receiver, name) || args.iter().any(|a| mentions(&a.expr, name))
        }
        ExprKind::StructLit { fields, .. } => fields.iter().any(|f| mentions(&f.value, name)),
        ExprKind::If { binding, cond, then, otherwise } => {
            let shadowed = binding.as_ref().is_some_and(|(b, _)| b == name);
            mentions(cond, name)
                || (!shadowed && block_mentions(then, name))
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
            let (in_header, var) = match &f.kind {
                ForKind::Infinite => (false, None),
                ForKind::Cond(c) => (mentions(c, name), None),
                ForKind::Range { var, start, end, .. } => (mentions(start, name) || mentions(end, name), Some(var)),
                ForKind::Each { var, iter, .. } => (mentions(iter, name), Some(var)),
            };
            let shadowed = var.is_some_and(|v| v == name);
            in_header || (!shadowed && block_mentions(&f.body, name))
        }
    }
}

/// Whether control can never reach the end of `block`.
pub fn block_diverges(block: &Block, info: &Info) -> bool {
    block.stmts.iter().any(|s| stmt_diverges(s, info))
}

fn stmt_diverges(stmt: &Stmt, info: &Info) -> bool {
    match stmt {
        Stmt::Return(..) => true,
        Stmt::Expr(e) => expr_diverges(e, info),
        Stmt::For(f) => matches!(f.kind, ForKind::Infinite) && !block_breaks(&f.body),
        _ => false,
    }
}

fn expr_diverges(expr: &Expr, info: &Info) -> bool {
    match &expr.kind {
        ExprKind::Call { callee, .. } => callee == "panic",
        ExprKind::MethodCall { receiver, method, .. } => {
            info.module_calls.contains(&expr.id)
                && matches!(&receiver.kind, ExprKind::Ident(m) if m == "os")
                && method == "exit"
        }
        ExprKind::TryCatch { body, handler, .. } => block_diverges(body, info) && block_diverges(handler, info),
        ExprKind::If { then, otherwise: Some(otherwise), .. } => {
            block_diverges(then, info)
                && match otherwise.as_ref() {
                    Else::Block(b) => block_diverges(b, info),
                    Else::If(e) => expr_diverges(e, info),
                }
        }
        // The checker guarantees that a `match` is exhaustive.
        ExprKind::Match { arms, .. } => {
            !arms.is_empty()
                && arms.iter().all(|arm| match &arm.body {
                    ArmBody::Expr(e) => expr_diverges(e, info),
                    ArmBody::Block(b) => block_diverges(b, info),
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
        ExprKind::Map(entries) => entries.iter().any(|(k, v)| expr_breaks(k) || expr_breaks(v)),
        ExprKind::Propagate(inner) => expr_breaks(inner),
        ExprKind::Or { value, handler, .. } => {
            expr_breaks(value)
                || match handler {
                    OrHandler::Value(fallback) => expr_breaks(fallback),
                    OrHandler::Block(block) => block_breaks(block),
                }
        }
        ExprKind::TryCatch { body, handler, .. } => block_breaks(body) || block_breaks(handler),
        ExprKind::If { cond, then, otherwise, .. } => {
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
        ExprKind::Index(base, index) => expr_breaks(base) || expr_breaks(index),
        ExprKind::Binary(_, l, r) => expr_breaks(l) || expr_breaks(r),
        ExprKind::List(items) => items.iter().any(expr_breaks),
        ExprKind::Call { args, .. } => args.iter().any(|a| expr_breaks(&a.expr)),
        ExprKind::MethodCall { receiver, args, .. } => {
            expr_breaks(receiver) || args.iter().any(|a| expr_breaks(&a.expr))
        }
        ExprKind::StructLit { fields, .. } => fields.iter().any(|f| expr_breaks(&f.value)),
        ExprKind::Str(segments) => segments.iter().any(|s| match s {
            StrSegment::Expr(e) => expr_breaks(e),
            StrSegment::Text(_) => false,
        }),
        // A `break` inside a closure or a task belongs to it.
        ExprKind::Int(_)
        | ExprKind::Bool(_)
        | ExprKind::None
        | ExprKind::Ident(_)
        | ExprKind::TypePath(..)
        | ExprKind::Closure(_)
        | ExprKind::Spawn(_)
        | ExprKind::ChanNew { .. } => false,
        ExprKind::Send { chan, value } => expr_breaks(chan) || expr_breaks(value),
        ExprKind::Recv(chan) => expr_breaks(chan),
        ExprKind::Scope(b) => block_breaks(b),
        ExprKind::Select(arms) => arms.iter().any(|arm| match &arm.body {
            ArmBody::Expr(e) => expr_breaks(e),
            ArmBody::Block(b) => block_breaks(b),
        }),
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
    fn struct_may_contain_a_list_of_itself() {
        let errs = errors("struct Node {\n kids: []Node\n}\nfn main() { }");
        assert!(errs.is_empty(), "{errs:?}");
    }

    #[test]
    fn orders_types_by_containment() {
        let program = parse("struct A {\n b: B\n}\nstruct B {\n x: int\n}\nfn main() { }").unwrap();
        let info = check(&program).unwrap();
        assert_eq!(info.type_order, vec!["B", "A"]);
    }

    #[test]
    fn boxes_recursive_enum_fields() {
        let src = "struct Wrap {\n t: Tree\n}\nenum Tree {\n Leaf\n Node(left: Tree, value: int, inner: Wrap, next: ?Tree, kids: []Tree)\n}\nfn main() { }";
        let info = check(&parse(src).unwrap()).unwrap();
        assert_eq!(info.enums["Tree"].variants[1].boxed, vec![true, false, true, true, false]);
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

    #[test]
    fn coerces_values_to_optionals() {
        let src = "fn f(x: int) -> ?int {\n if x > 0 { return x }\n return none\n}\nfn main() {\n let a: ?int = 3\n let b = if true { 1 } else { none }\n}";
        assert_eq!(errors(src), vec!["`none` is not a value of type `int`"]);
    }

    #[test]
    fn rejects_mutation_while_iterating() {
        let src = "fn main() {\n var xs = [1, 2]\n for x in xs {\n xs.push(x)\n }\n}";
        assert_eq!(errors(src), vec!["cannot modify `xs` while iterating over it"]);
    }
}
