//! C code generator for checked Lu0 programs.
//!
//! The output is a single GNU C11 file: the runtime header followed by the
//! program. `if` and `match` expressions use GNU statement expressions
//! (`({ ... })`), supported by both clang and gcc.
//!
//! Lu evaluates operands left to right, but C leaves the order of function
//! arguments and initializers unspecified. When an operand list contains an
//! operand with effects, every operand is first stored in a temporary, in
//! source order. In an assignment, the value is evaluated before the place.
//!
//! Enums are tagged unions. Recursive enum fields hold a pointer to a heap
//! copy; the checker guarantees they are never mutated in place, so copies
//! of an enum value can safely share them.
//!
//! Lists and optionals are monomorphised: every `[]T` and `?T` in the
//! program gets its own C struct and helper functions. A list is a header
//! `{ptr, len, cap}`; copying the header shares the buffer, which is safe
//! because Lu moves values instead of copying them (`clone()` deep-copies).
//!
//! Concurrency: a task runs a closure on its own thread (see the runtime).
//! Handles (`chan[T]`, `Task[T]`, `Mutex[T]`, `Shared[T]`, `Atomic[int]`)
//! are pointers, so copies of a handle share the same value.
//!
//! A function value is `{env, call}`: `call(env, args...)` runs it. Each
//! closure literal becomes a C function taking its environment, the struct
//! of its captures. A closure that does not escape points to the captured
//! variables, in a compound literal that lives until the call returns; one
//! that escapes owns a heap copy of them.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::ast::*;
use crate::checker::{builtin_method, ClosureInfo, Coercion, Handle, Info, JsonOp, Ty, VariantInfo};
use crate::source::SourceMap;

const RUNTIME: &str = include_str!("../runtime/lu_rt.h");

/// `script` is the browser part as JavaScript, for `http.script()`.
pub fn generate(program: &Program, info: &Info, map: &SourceMap, script: Option<&str>) -> String {
    let mut gen = Gen {
        info,
        out: String::new(),
        indent: 0,
        scopes: Vec::new(),
        counter: 0,
        line_starts: map
            .files
            .iter()
            .map(|f| std::iter::once(0).chain(f.src.match_indices('\n').map(|(i, _)| i + 1)).collect())
            .collect(),
        map,
        current_ret: Ty::Unit,
        try_stack: Vec::new(),
        lifted: String::new(),
        fn_ref_thunks: HashSet::new(),
        task_scopes: Vec::new(),
    };
    gen.program(program, script.unwrap_or(""));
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
    /// Line start offsets of each file, relative to the file.
    line_starts: Vec<Vec<usize>>,
    map: &'a SourceMap,
    /// Return type of the function being generated.
    current_ret: Ty,
    /// Enclosing `try` blocks: (catch label, error variable, its type). `?`
    /// jumps to the last one.
    try_stack: Vec<(String, String, Ty)>,
    /// Closure functions and environments of the function being generated,
    /// emitted before it.
    lifted: String,
    /// Functions used as values that already have an adapter.
    fn_ref_thunks: HashSet<String>,
    /// The `lu_scope` variables of the enclosing `scope` blocks (outside closures).
    task_scopes: Vec<String>,
}

// ---------------------------------------------------------------- naming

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

/// `lu_vt_<interface>_<type>`: the method table of a type for an interface.
fn vtable_name(iface: &Ty, source: &Ty) -> String {
    let Ty::Iface(name, _) = iface else { unreachable!() };
    format!("lu_vt_{}{name}_{}", name.len(), type_key(source))
}

/// The adapter from an interface method to the method of a concrete type.
fn thunk_name(iface: &str, source: &Ty, method: &str) -> String {
    format!("lu_dyn_{}_{}", type_key(source), mangle(iface, method))
}

/// A unique identifier for a type: `i`, `s`, `T4Node`, `Li` (`[]int`), `Os` (`?str`).
pub fn type_key(ty: &Ty) -> String {
    match ty {
        Ty::Int => "i".into(),
        Ty::Bool => "b".into(),
        Ty::Str => "s".into(),
        Ty::Struct(name, _) | Ty::Enum(name, _) | Ty::Iface(name, _) => format!("T{}{name}", name.len()),
        Ty::List(inner) => format!("L{}", type_key(inner)),
        Ty::Optional(inner) => format!("O{}", type_key(inner)),
        Ty::Map(k, v) => format!("M{}{}", type_key(k), type_key(v)),
        Ty::Result(value, err) => format!("R{}{}", type_key(value), type_key(err)),
        Ty::Handle(h, inner) => format!("H{}{}", crate::mono::handle_code(*h), type_key(inner)),
        // `F`, the parameter count, a mode letter and key per parameter, the result.
        Ty::Fn(params, ret) => {
            let keys: String = params.iter().map(|(m, t)| format!("{}{}", mode_key(*m), type_key(t))).collect();
            format!("F{}{keys}{}", params.len(), type_key(ret))
        }
        Ty::ErrorT => "e".into(),
        Ty::Json => "j".into(),
        Ty::Unit | Ty::Never | Ty::Error => "v".into(),
        Ty::Param(_) | Ty::Var(_) => unreachable!("generic types are expanded before code generation"),
    }
}

fn mode_key(mode: Mode) -> char {
    match mode {
        Mode::Read => 'r',
        Mode::Mut => 'm',
        Mode::Own => 'o',
    }
}

/// The C parameter for a Lu parameter: `mut` ones are pointers.
fn c_param(mode: Mode, ty: &Ty, name: &str) -> String {
    let star = if mode == Mode::Mut { " *" } else { " " };
    format!("{}{star}{name}", c_type(ty))
}

fn c_type(ty: &Ty) -> String {
    match ty {
        Ty::Int => "int64_t".into(),
        Ty::Bool => "bool".into(),
        Ty::Str => "lu_str".into(),
        Ty::Struct(name, _) | Ty::Enum(name, _) | Ty::Iface(name, _) => format!("Lu_{name}"),
        Ty::List(_) | Ty::Optional(_) | Ty::Map(..) | Ty::Result(..) | Ty::Fn(..) | Ty::Handle(..) => format!("lu_{}", type_key(ty)),
        Ty::ErrorT => "lu_error".into(),
        Ty::Json => "lu_str".into(),
        Ty::Unit | Ty::Never | Ty::Error => "void".into(),
        Ty::Param(_) | Ty::Var(_) => unreachable!("generic types are expanded before code generation"),
    }
}

fn has_value(ty: &Ty) -> bool {
    !matches!(ty, Ty::Unit | Ty::Never | Ty::Error)
}

/// Whether `clone()` on this type needs a generated function.
fn needs_clone_fn(ty: &Ty) -> bool {
    matches!(ty, Ty::Struct(..) | Ty::Enum(..) | Ty::Iface(..) | Ty::List(_) | Ty::Optional(_) | Ty::Map(..) | Ty::Result(..))
}

fn clone_expr(ty: &Ty, c: &str) -> String {
    if needs_clone_fn(ty) {
        format!("lu_clone_{}({c})", type_key(ty))
    } else {
        c.to_string() // ints, bools, strings and errors, which are immutable
    }
}

/// A JSON string literal.
pub fn json_text(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The JSON key of a field: a trailing `_` is left out, so a field `type_`
/// stands for the key `type` (a Lu keyword).
pub fn json_key(field: &str) -> String {
    field.strip_suffix('_').filter(|k| !k.is_empty()).unwrap_or(field).to_string()
}

/// A schema object with a `description` first.
fn with_description(schema: &str, doc: &str) -> String {
    let rest = &schema[1..];
    let sep = if rest.starts_with('}') { "" } else { "," };
    format!("{{\"description\":{}{sep}{rest}", json_text(doc))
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
/// operations that may panic (the first panic must be the leftmost one).
fn has_effects(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::TypePath(..) => false,
        ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::None | ExprKind::Ident(_) | ExprKind::Closure(_) => false,
        ExprKind::Spawn(_)
        | ExprKind::ChanNew { .. }
        | ExprKind::Send { .. }
        | ExprKind::Recv(_)
        | ExprKind::Select(_)
        | ExprKind::Scope(_) => true,
        ExprKind::Call { .. }
        | ExprKind::Propagate(_)
        | ExprKind::Or { .. }
        | ExprKind::TryCatch { .. }
        | ExprKind::MethodCall { .. }
        | ExprKind::If { .. }
        | ExprKind::Match { .. }
        | ExprKind::Index(..)
        | ExprKind::Unary(UnOp::Neg, _) => true,
        ExprKind::Binary(BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem, ..) => true,
        ExprKind::Str(segments) => segments.iter().any(|s| match s {
            StrSegment::Expr(e) => has_effects(e),
            StrSegment::Text(_) => false,
        }),
        ExprKind::List(items) => items.iter().any(has_effects),
        ExprKind::Map(entries) => entries.iter().any(|(k, v)| has_effects(k) || has_effects(v)),
        ExprKind::Unary(UnOp::Not, e) | ExprKind::Field(e, ..) => has_effects(e),
        ExprKind::Binary(_, l, r) => has_effects(l) || has_effects(r),
        ExprKind::StructLit { fields, .. } => fields.iter().any(|f| has_effects(&f.value)),
    }
}

fn contains_index(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Index(..) => true,
        ExprKind::Field(base, ..) => contains_index(base),
        _ => false,
    }
}

/// The JSON Schema of a type, with the doc comments of structs and fields
/// as descriptions. A struct inside itself is any value (`{}`).
pub fn json_schema(info: &Info, ty: &Ty, visiting: &mut Vec<String>) -> String {
    match ty {
        Ty::Int => r#"{"type":"integer"}"#.to_string(),
        Ty::Bool => r#"{"type":"boolean"}"#.to_string(),
        Ty::Str => r#"{"type":"string"}"#.to_string(),
        Ty::List(item) => format!(r#"{{"type":"array","items":{}}}"#, json_schema(info, item, visiting)),
        Ty::Optional(inner) => format!(r#"{{"anyOf":[{},{{"type":"null"}}]}}"#, json_schema(info, inner, visiting)),
        Ty::Map(_, value) => format!(r#"{{"type":"object","additionalProperties":{}}}"#, json_schema(info, value, visiting)),
        Ty::Enum(name, _) => {
            let names: Vec<String> = info.enums[name].variants.iter().map(|v| json_text(&v.name)).collect();
            format!(r#"{{"type":"string","enum":[{}]}}"#, names.join(","))
        }
        Ty::Struct(name, _) if !visiting.contains(name) => {
            visiting.push(name.clone());
            let s = &info.structs[name];
            let mut props = Vec::new();
            let mut required = Vec::new();
            for ((field, fty), doc) in s.fields.iter().zip(&s.field_docs) {
                // An optional field may be left out: its schema is the inner one.
                let (inner, optional) = match fty {
                    Ty::Optional(inner) => (inner.as_ref(), true),
                    other => (other, false),
                };
                let mut schema = json_schema(info, inner, visiting);
                if let Some(doc) = doc {
                    schema = with_description(&schema, doc);
                }
                let key = json_key(field);
                props.push(format!("{}:{schema}", json_text(&key)));
                if !optional {
                    required.push(json_text(&key));
                }
            }
            visiting.pop();
            let schema = format!(
                r#"{{"type":"object","properties":{{{}}},"required":[{}],"additionalProperties":false}}"#,
                props.join(","),
                required.join(",")
            );
            match &s.doc {
                Some(doc) => with_description(&schema, doc),
                None => schema,
            }
        }
        _ => "{}".to_string(), // `Json`, or a struct inside itself
    }
}

// ------------------------------------------------------------- type graph

/// Every list, optional, map and result type the program uses, plus the ones
/// built-in methods and the standard library need, sorted for deterministic
/// output.
fn composite_types(info: &Info) -> Vec<Ty> {
    fn add(ty: &Ty, set: &mut HashSet<Ty>) {
        match ty {
            Ty::List(inner) => {
                if set.insert(ty.clone()) {
                    add(inner, set);
                    add(&Ty::Optional(inner.clone()), set); // for `pop`
                }
            }
            Ty::Optional(inner) => {
                if set.insert(ty.clone()) {
                    add(inner, set);
                }
            }
            Ty::Result(value, err) => {
                if set.insert(ty.clone()) {
                    add(value, set);
                    add(err, set);
                }
            }
            Ty::Map(k, v) => {
                if set.insert(ty.clone()) {
                    // For `keys`, `values`, `get` and `remove`.
                    add(&Ty::List(k.clone()), set);
                    add(&Ty::List(v.clone()), set);
                    add(&Ty::Optional(v.clone()), set);
                }
            }
            Ty::Fn(params, ret) => {
                if set.insert(ty.clone()) {
                    for (_, t) in params {
                        add(t, set);
                    }
                    add(ret, set);
                }
            }
            Ty::Handle(h, inner) => {
                if set.insert(ty.clone()) {
                    add(inner, set);
                    match h {
                        Handle::Chan => add(&Ty::Optional(inner.clone()), set), // received values
                        Handle::Task => add(&Ty::Fn(Vec::new(), inner.clone()), set), // the task's body
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let mut set = HashSet::new();
    let mut all: Vec<&Ty> = Vec::new();
    for s in info.structs.values() {
        all.extend(s.fields.iter().map(|(_, t)| t));
    }
    for e in info.enums.values() {
        for v in &e.variants {
            all.extend(v.fields.iter().map(|(_, t)| t));
        }
    }
    for sig in info.fns.values().chain(info.methods.values().map(|m| &m.sig)) {
        all.extend(sig.params.iter().map(|(_, _, t)| t));
        all.push(&sig.ret);
    }
    all.extend(info.expr_types.values());
    all.extend(info.coercions.values().map(|c| c.target()));
    for ty in all {
        add(ty, &mut set);
    }
    // Needed by string methods and the standard library.
    let str_list = Ty::List(Box::new(Ty::Str));
    for ty in [
        str_list.clone(),
        Ty::Optional(Box::new(Ty::Int)),
        Ty::Optional(Box::new(Ty::Str)),
        Ty::fallible(Ty::Str),
        Ty::fallible(Ty::Unit),
        Ty::fallible(str_list),
    ] {
        add(&ty, &mut set);
    }
    let mut types: Vec<Ty> = set.into_iter().collect();
    types.sort_by_key(type_key);
    types
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Node {
    User(String),
    /// An optional or result type: it contains its inner type by value.
    Wrapper(Ty),
}

/// The struct definitions a value of type `ty` needs to be complete.
fn value_nodes(ty: &Ty) -> Vec<Node> {
    match ty {
        Ty::Struct(name, _) | Ty::Enum(name, _) => vec![Node::User(name.clone())],
        Ty::Optional(_) | Ty::Result(..) => vec![Node::Wrapper(ty.clone())],
        _ => Vec::new(), // lists and maps are defined first and hold only pointers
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

    /// The site of a global offset for runtime panics: file index << 32 | line.
    fn src_line(&self, offset: usize) -> u64 {
        let index = self.map.file_index(offset);
        let local = offset - self.map.files[index].base;
        let line = match self.line_starts[index].binary_search(&local) {
            Ok(i) => i + 1,
            Err(i) => i,
        };
        ((index as u64) << 32) | line as u64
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
        match &ty.kind {
            TypeKind::List(inner) => Ty::List(Box::new(self.resolve(inner))),
            TypeKind::Optional(inner) => Ty::Optional(Box::new(self.resolve(inner))),
            TypeKind::Result(value, err) => Ty::Result(
                Box::new(value.as_ref().map_or(Ty::Unit, |v| self.resolve(v))),
                Box::new(err.as_ref().map_or(Ty::ErrorT, |e| self.resolve(e))),
            ),
            TypeKind::Map(k, v) => Ty::Map(Box::new(self.resolve(k)), Box::new(self.resolve(v))),
            TypeKind::Fn(params, ret) => Ty::Fn(
                params.iter().map(|(m, t)| (*m, self.resolve(t))).collect(),
                Box::new(ret.as_ref().map_or(Ty::Unit, |r| self.resolve(r))),
            ),
            TypeKind::App(name, args) if Handle::from_name(name).is_some() => {
                Ty::Handle(Handle::from_name(name).unwrap(), Box::new(self.resolve(&args[0])))
            }
            TypeKind::App(..) => unreachable!("generic types are expanded before code generation"),
            TypeKind::Named(name) => match name.as_str() {
                "Error" => Ty::ErrorT,
                "int" => Ty::Int,
                "bool" => Ty::Bool,
                "str" => Ty::Str,
                "Task" => Ty::Handle(Handle::Task, Box::new(Ty::Unit)),
                "Json" => Ty::Json,
                name if self.info.is_enum(name) => Ty::Enum(name.to_string(), Vec::new()),
                name => Ty::Struct(name.to_string(), Vec::new()),
            },
        }
    }

    /// A successful `!` (or `!E`) result of the current function.
    fn ok_unit(&self) -> String {
        format!("(({}){{.ok = true}})", c_type(&self.current_ret))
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

    fn program(&mut self, program: &Program, script: &str) {
        self.line("/* Generated by luc0, the Lu0 bootstrap compiler. Do not edit. */");
        let files: Vec<String> = self.map.files.iter().map(|f| format!("\"{}\"", c_string(&f.path))).collect();
        self.line(&format!("#define LU_FILES {{{}}}", files.join(", ")));
        self.out.push_str(RUNTIME);
        self.line("");
        self.line(&format!("static const lu_str lu_script = {};", str_literal(script)));

        let info = self.info;
        let composites = composite_types(info);
        let mut interfaces: Vec<&String> = info.interfaces.keys().collect();
        interfaces.sort();
        for name in &info.type_order {
            self.line(&format!("typedef struct Lu_{name} Lu_{name};"));
        }
        for name in &interfaces {
            self.line(&format!("typedef struct Lu_{name} Lu_{name};"));
            self.line(&format!("typedef struct lu_vt_{name} lu_vt_{name};"));
        }
        for ty in &composites {
            let c = c_type(ty);
            match ty {
                Ty::Handle(Handle::Chan, _) => self.line(&format!("typedef lu_chan *{c};")),
                Ty::Handle(Handle::Atomic, _) => self.line(&format!("typedef lu_atomic *{c};")),
                Ty::Handle(..) => self.line(&format!("typedef struct {c}_s *{c};")),
                _ => self.line(&format!("typedef struct {c} {c};")),
            }
        }
        for name in &info.type_order {
            if let Some(e) = info.enums.get(name) {
                let tags: Vec<String> =
                    e.variants.iter().enumerate().map(|(i, v)| format!("{} = {i}", tag(name, &v.name))).collect();
                self.line(&format!("enum {{ {} }};", tags.join(", ")));
            }
        }
        self.line("");

        // Interface values are a pointer to a boxed value and a pointer to its
        // method table; both are defined first.
        for name in &interfaces {
            self.interface_definition(name);
        }
        // Lists and maps only point to their items, so they can be defined first.
        for ty in &composites {
            match ty {
                Ty::List(item) => {
                    self.line(&format!("struct {} {{ {} *ptr; int64_t len; int64_t cap; }};", c_type(ty), c_type(item)));
                }
                Ty::Map(k, v) => self.line(&format!(
                    "struct {} {{ {} *keys; {} *vals; bool *alive; int64_t n; int64_t cap; int64_t len; int64_t *slots; int64_t nslots; }};",
                    c_type(ty),
                    c_type(k),
                    c_type(v)
                )),
                Ty::Fn(params, ret) => {
                    let mut ps = vec!["void *env".to_string()];
                    ps.extend(params.iter().enumerate().map(|(i, (m, t))| c_param(*m, t, &format!("a{i}"))));
                    self.line(&format!("struct {} {{ void *env; {} (*call)({}); }};", c_type(ty), c_type(ret), ps.join(", ")));
                }
                _ => {}
            }
        }
        self.value_type_definitions(&composites);
        self.handle_definitions(&composites);
        self.line("");

        let clone_types = self.clone_types(&composites);
        for ty in &clone_types {
            let c = c_type(ty);
            self.line(&format!("static {c} lu_clone_{}({c} v);", type_key(ty)));
        }
        for ty in &composites {
            if let Ty::List(item) = ty {
                self.list_helpers(ty, item);
            }
        }
        for ty in &composites {
            if let Ty::Map(k, v) = ty {
                self.map_helpers(ty, k, v);
            }
        }
        self.clone_functions(&clone_types);
        self.string_split();
        self.std_helpers();

        for name in &info.type_order {
            if let Some(e) = info.enums.get(name) {
                for v in &e.variants {
                    self.constructor(name, v);
                }
            }
        }
        self.json_codecs();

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
        self.method_tables();

        for item in &program.items {
            if let Item::Fn(f) = item {
                self.function(f);
            }
        }

        self.line("int main(int argc, char **argv) {");
        self.line("    lu_argc = argc;");
        self.line("    lu_argv = argv;");
        // A `main` with a `uses` clause runs within its capabilities.
        let main = if info.fns.contains_key("main__guard") { "lu_fn_main__guard" } else { "lu_fn_main" };
        if info.main_fallible {
            let result = c_type(&Ty::fallible(Ty::Unit));
            self.line(&format!("    {result} r = {main}();"));
            self.line("    if (!r.ok) {");
            self.line("        fflush(stdout);");
            self.line("        fprintf(stderr, \"error: %.*s\\n\", (int)r.err.message.len, (const char *)r.err.message.ptr);");
            self.line("        return 1;");
            self.line("    }");
        } else {
            self.line(&format!("    {main}();"));
        }
        self.line("    return 0;");
        self.line("}");
    }

    /// The values behind task, mutex and shared handles, and the thread entry
    /// of each task type.
    fn handle_definitions(&mut self, composites: &[Ty]) {
        for ty in composites {
            let Ty::Handle(h, inner) = ty else { continue };
            let c = c_type(ty);
            let value = c_type(inner);
            match h {
                Handle::Task => {
                    let body = c_type(&Ty::Fn(Vec::new(), inner.clone()));
                    let result = if has_value(inner) { format!(" {value} result;") } else { String::new() };
                    self.line(&format!("struct {c}_s {{ bool done; {body} body;{result} }};"));
                    let run = if has_value(inner) { "t->result = t->body.call(t->body.env);" } else { "t->body.call(t->body.env);" };
                    self.line(&format!(
                        "static void *lu_run_{}(void *p) {{ {c} t = p; {run} lu_task_finish(&t->done); return NULL; }}",
                        type_key(ty)
                    ));
                }
                Handle::Mutex => self.line(&format!("struct {c}_s {{ lu_lock_t mu; {value} value; }};")),
                Handle::Shared => self.line(&format!("struct {c}_s {{ {value} value; }};")),
                Handle::Chan | Handle::Atomic => {}
            }
        }
    }

    /// Defines structs, enums, optionals and results so that every type comes after
    /// the types it contains by value.
    fn value_type_definitions(&mut self, composites: &[Ty]) {
        let info = self.info;
        let mut nodes: Vec<Node> = info.type_order.iter().map(|n| Node::User(n.clone())).collect();
        nodes.extend(
            composites.iter().filter(|t| matches!(t, Ty::Optional(_) | Ty::Result(..))).map(|t| Node::Wrapper(t.clone())),
        );

        let deps = |node: &Node| -> Vec<Node> {
            match node {
                Node::Wrapper(Ty::Optional(inner)) => value_nodes(inner),
                Node::Wrapper(Ty::Result(value, err)) => {
                    let mut nodes = value_nodes(value);
                    nodes.extend(value_nodes(err));
                    nodes
                }
                Node::Wrapper(_) => Vec::new(),
                Node::User(name) => {
                    if let Some(s) = info.structs.get(name) {
                        s.fields.iter().flat_map(|(_, t)| value_nodes(t)).collect()
                    } else {
                        let e = &info.enums[name];
                        e.variants
                            .iter()
                            .flat_map(|v| v.fields.iter().zip(&v.boxed))
                            .filter(|(_, boxed)| !**boxed)
                            .flat_map(|((_, t), _)| value_nodes(t))
                            .collect()
                    }
                }
            }
        };

        fn visit(node: &Node, deps: &dyn Fn(&Node) -> Vec<Node>, done: &mut HashSet<Node>, order: &mut Vec<Node>) {
            if !done.insert(node.clone()) {
                return;
            }
            for dep in deps(node) {
                visit(&dep, deps, done, order);
            }
            order.push(node.clone());
        }
        let mut done = HashSet::new();
        let mut order = Vec::new();
        for node in &nodes {
            visit(node, &deps, &mut done, &mut order);
        }
        for node in order {
            match node {
                Node::User(name) => self.type_definition(&name),
                Node::Wrapper(ty) => match &ty {
                    Ty::Optional(inner) => {
                        self.line(&format!("struct {} {{ bool some; {} value; }};", c_type(&ty), c_type(inner)));
                    }
                    Ty::Result(inner, err) if **inner == Ty::Unit => {
                        self.line(&format!("struct {} {{ bool ok; {} err; }};", c_type(&ty), c_type(err)));
                    }
                    Ty::Result(inner, err) => {
                        self.line(&format!("struct {} {{ bool ok; {} value; {} err; }};", c_type(&ty), c_type(inner), c_type(err)));
                    }
                    _ => unreachable!(),
                },
            }
        }
    }

    /// `struct lu_vt_I { ... }` and `struct Lu_I { void *data; const lu_vt_I *vt; }`.
    fn interface_definition(&mut self, name: &str) {
        let info = self.info;
        let iface = &info.interfaces[name];
        self.line(&format!("struct lu_vt_{name} {{"));
        for (method, m) in &iface.methods {
            let mut params = vec!["void *self".to_string()];
            for (i, (_, mode, ty)) in m.sig.params.iter().enumerate() {
                let star = if *mode == Mode::Mut { " *" } else { " " };
                params.push(format!("{}{star}a{i}", c_type(ty)));
            }
            self.line(&format!("    {} (*m_{method})({});", c_type(&m.sig.ret), params.join(", ")));
        }
        self.line("    void *(*clone)(void *self);");
        self.line("};");
        self.line(&format!("struct Lu_{name} {{ void *data; const lu_vt_{name} *vt; }};"));
    }

    /// For every type used as an interface value: adapters that call its methods
    /// on the boxed value, and the static method table.
    fn method_tables(&mut self) {
        let info = self.info;
        let mut pairs: Vec<(String, Ty, Ty)> = Vec::new();
        for (id, coercion) in &info.coercions {
            if let Some(iface) = coercion.iface() {
                let source = info.expr_types[id].clone();
                let key = vtable_name(iface, &source);
                if !pairs.iter().any(|(k, ..)| *k == key) {
                    pairs.push((key, source, iface.clone()));
                }
            }
        }
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        for (table, source, iface) in pairs {
            let Ty::Iface(iface_name, _) = &iface else { unreachable!() };
            let type_name = source.type_name().unwrap().to_string();
            let s = c_type(&source);
            let mut entries = Vec::new();
            for (method, m) in &info.interfaces[iface_name].methods {
                let thunk = thunk_name(iface_name, &source, method);
                let mut params = vec!["void *self".to_string()];
                let mut args = Vec::new();
                let receiver = if m.recv_mode == Mode::Mut { format!("({s} *)self") } else { format!("*({s} *)self") };
                args.push(receiver);
                for (i, (_, mode, ty)) in m.sig.params.iter().enumerate() {
                    let star = if *mode == Mode::Mut { " *" } else { " " };
                    params.push(format!("{}{star}a{i}", c_type(ty)));
                    args.push(format!("a{i}"));
                }
                let call = format!("{}({})", method_name(&type_name, method), args.join(", "));
                let body = if has_value(&m.sig.ret) { format!("return {call};") } else { format!("{call};") };
                self.line(&format!("static {} {thunk}({}) {{ {body} }}", c_type(&m.sig.ret), params.join(", ")));
                entries.push(thunk);
            }
            let clone = thunk_name(iface_name, &source, "clone");
            let copy = clone_expr(&source, &format!("*({s} *)self"));
            self.line(&format!("static void *{clone}(void *self) {{ {s} *p = lu_alloc(sizeof *p); *p = {copy}; return p; }}"));
            entries.push(clone);
            self.line(&format!("static const lu_vt_{iface_name} {table} = {{ {} }};", entries.join(", ")));
        }
        self.line("");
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

    fn list_helpers(&mut self, list: &Ty, item: &Ty) {
        let l = c_type(list);
        let e = c_type(item);
        let opt = c_type(&Ty::Optional(Box::new(item.clone())));
        let text = format!(
            "static {l} {l}_from(int64_t n, const {e} *items) {{
    {l} l = {{0}};
    if (n > 0) {{ l.ptr = lu_alloc(n * (int64_t)sizeof({e})); memcpy(l.ptr, items, (size_t)n * sizeof({e})); }}
    l.len = n; l.cap = n;
    return l;
}}
static void {l}_push({l} *l, {e} v) {{
    if (l->len == l->cap) {{
        int64_t cap = l->cap ? l->cap * 2 : 4;
        {e} *p = lu_alloc(cap * (int64_t)sizeof({e}));
        if (l->len > 0) memcpy(p, l->ptr, (size_t)l->len * sizeof({e}));
        l->ptr = p; l->cap = cap;
    }}
    l->ptr[l->len++] = v;
}}
static {opt} {l}_pop({l} *l) {{
    {opt} r = {{0}};
    if (l->len > 0) {{ r.some = true; r.value = l->ptr[--l->len]; }}
    return r;
}}
static {e} {l}_get({l} l, int64_t i, int64_t line) {{
    if (i < 0 || i >= l.len) lu_index_panic(i, l.len, line);
    return l.ptr[i];
}}
static {e} *{l}_at({l} *l, int64_t i, int64_t line) {{
    if (i < 0 || i >= l->len) lu_index_panic(i, l->len, line);
    return &l->ptr[i];
}}
"
        );
        self.out.push_str(&text);
    }

    /// `lu_clone_<key>` for every struct, enum, list and optional: deep copies.
    /// Every type with a generated `lu_clone_*` function.
    fn clone_types(&self, composites: &[Ty]) -> Vec<Ty> {
        let info = self.info;
        let mut types: Vec<Ty> = info
            .type_order
            .iter()
            .map(|n| if info.is_enum(n) { Ty::Enum(n.clone(), Vec::new()) } else { Ty::Struct(n.clone(), Vec::new()) })
            .collect();
        let mut interfaces: Vec<&String> = info.interfaces.keys().collect();
        interfaces.sort();
        types.extend(interfaces.into_iter().map(|n| Ty::Iface(n.clone(), Vec::new())));
        types.extend(composites.iter().cloned());
        types
    }

    /// Definitions of the `lu_clone_*` functions, declared earlier.
    fn clone_functions(&mut self, types: &[Ty]) {
        let info = self.info;
        for ty in types {
            let c = c_type(ty);
            self.line(&format!("static {c} lu_clone_{}({c} v) {{", type_key(ty)));
            self.line(&format!("    {c} r = v;"));
            match ty {
                Ty::Struct(name, _) => {
                    for (field, fty) in &info.structs[name].fields {
                        if needs_clone_fn(fty) {
                            let value = clone_expr(fty, &format!("v.f_{field}"));
                            self.line(&format!("    r.f_{field} = {value};"));
                        }
                    }
                }
                Ty::Enum(name, _) => {
                    for variant in &info.enums[name].variants {
                        let fields: Vec<_> = variant
                            .fields
                            .iter()
                            .zip(&variant.boxed)
                            .filter(|((_, fty), boxed)| **boxed || needs_clone_fn(fty))
                            .collect();
                        if fields.is_empty() {
                            continue;
                        }
                        self.line(&format!("    if (v.tag == {}) {{", tag(name, &variant.name)));
                        for ((field, fty), boxed) in fields {
                            let member = format!("u.v_{}.f_{field}", variant.name);
                            if *boxed {
                                let ft = c_type(fty);
                                let value = clone_expr(fty, &format!("*v.{member}"));
                                self.line(&format!("        {{ {ft} *p = lu_alloc(sizeof *p); *p = {value}; r.{member} = p; }}"));
                            } else {
                                let value = clone_expr(fty, &format!("v.{member}"));
                                self.line(&format!("        r.{member} = {value};"));
                            }
                        }
                        self.line("    }");
                    }
                }
                Ty::List(item) => {
                    self.line(&format!("    r = {c}_from(v.len, v.ptr);"));
                    if needs_clone_fn(item) {
                        let value = clone_expr(item, "v.ptr[i]");
                        self.line(&format!("    for (int64_t i = 0; i < v.len; i++) r.ptr[i] = {value};"));
                    }
                }
                Ty::Optional(inner) => {
                    if needs_clone_fn(inner) {
                        let value = clone_expr(inner, "v.value");
                        self.line(&format!("    if (v.some) r.value = {value};"));
                    }
                }
                Ty::Result(inner, err) => {
                    if needs_clone_fn(inner) {
                        let value = clone_expr(inner, "v.value");
                        self.line(&format!("    if (v.ok) r.value = {value};"));
                    }
                    if needs_clone_fn(err) {
                        let value = clone_expr(err, "v.err");
                        self.line(&format!("    if (!v.ok) r.err = {value};"));
                    }
                }
                // The boxed value is copied through its method table.
                Ty::Iface(..) => self.line("    r.data = v.vt->clone(v.data);"),
                Ty::Map(_, value) => {
                    let item = clone_expr(value, "v.vals[i]");
                    self.line(&format!("    r = ({c}){{0}};"));
                    self.line(&format!("    for (int64_t i = 0; i < v.n; i++) if (v.alive[i]) {c}_set(&r, v.keys[i], {item});"));
                }
                _ => {}
            }
            self.line("    return r;");
            self.line("}");
        }
    }

    /// An insertion-ordered hash map: entries live in parallel arrays (with a
    /// tombstone flag for removed ones) and `slots` is an open-addressing
    /// index into them (0 = empty, -1 = removed, i + 1 = entry i).
    fn map_helpers(&mut self, map: &Ty, key: &Ty, value: &Ty) {
        let m = c_type(map);
        let k = c_type(key);
        let v = c_type(value);
        let h = type_key(key); // `i` or `s`: selects lu_hash_* and lu_eq_*
        let opt = c_type(&Ty::Optional(Box::new(value.clone())));
        // `get` and `values` return copies: the map keeps its own values.
        let got = clone_expr(value, "m.vals[found]");
        let each = clone_expr(value, "m.vals[i]");
        let keys = c_type(&Ty::List(Box::new(key.clone())));
        let vals = c_type(&Ty::List(Box::new(value.clone())));
        let text = format!(
            "static int64_t {m}_slot(const {m} *m, {k} key) {{
    uint64_t mask = (uint64_t)m->nslots - 1;
    uint64_t i = lu_hash_{h}(key) & mask;
    for (;;) {{
        int64_t s = m->slots[i];
        if (s == 0 || (s > 0 && lu_eq_{h}(m->keys[s - 1], key))) return (int64_t)i;
        i = (i + 1) & mask;
    }}
}}
static int64_t {m}_find(const {m} *m, {k} key) {{
    if (m->nslots == 0) return -1;
    int64_t s = m->slots[{m}_slot(m, key)];
    return s > 0 ? s - 1 : -1;
}}
/* Compacts the live entries (keeping their order) and rebuilds the index. */
static void {m}_rebuild({m} *m, int64_t need) {{
    int64_t nslots = 8;
    /* Room for twice as many entries, so that churn near the limit stays amortized. */
    while (nslots * 3 / 4 <= need * 2) nslots *= 2;
    int64_t cap = need > 4 ? need : 4;
    {k} *keys = lu_alloc(cap * (int64_t)sizeof({k}));
    {v} *vals = lu_alloc(cap * (int64_t)sizeof({v}));
    bool *alive = lu_alloc(cap);
    int64_t n = 0;
    for (int64_t i = 0; i < m->n; i++) {{
        if (!m->alive[i]) continue;
        keys[n] = m->keys[i]; vals[n] = m->vals[i]; alive[n] = true; n++;
    }}
    int64_t *slots = lu_alloc(nslots * (int64_t)sizeof(int64_t));
    memset(slots, 0, (size_t)nslots * sizeof(int64_t));
    m->keys = keys; m->vals = vals; m->alive = alive; m->n = n; m->cap = cap; m->len = n;
    m->slots = slots; m->nslots = nslots;
    for (int64_t i = 0; i < n; i++) m->slots[{m}_slot(m, keys[i])] = i + 1;
}}
static void {m}_set({m} *m, {k} key, {v} value) {{
    int64_t found = {m}_find(m, key);
    if (found >= 0) {{ m->vals[found] = value; return; }}
    if ((m->n + 1) * 4 > m->nslots * 3) {m}_rebuild(m, m->len + 1);
    if (m->n == m->cap) {{
        int64_t cap = m->cap * 2;
        {k} *keys = lu_alloc(cap * (int64_t)sizeof({k}));
        {v} *vals = lu_alloc(cap * (int64_t)sizeof({v}));
        bool *alive = lu_alloc(cap);
        memcpy(keys, m->keys, (size_t)m->n * sizeof({k}));
        memcpy(vals, m->vals, (size_t)m->n * sizeof({v}));
        memcpy(alive, m->alive, (size_t)m->n);
        m->keys = keys; m->vals = vals; m->alive = alive; m->cap = cap;
    }}
    m->keys[m->n] = key; m->vals[m->n] = value; m->alive[m->n] = true;
    m->slots[{m}_slot(m, key)] = m->n + 1;
    m->n++; m->len++;
}}
static {opt} {m}_get({m} m, {k} key) {{
    {opt} r = {{0}};
    int64_t found = {m}_find(&m, key);
    if (found >= 0) {{ r.some = true; r.value = {got}; }}
    return r;
}}
static bool {m}_has({m} m, {k} key) {{
    return {m}_find(&m, key) >= 0;
}}
static {opt} {m}_remove({m} *m, {k} key) {{
    {opt} r = {{0}};
    if (m->nslots == 0) return r;
    int64_t slot = {m}_slot(m, key);
    int64_t s = m->slots[slot];
    if (s <= 0) return r;
    r.some = true; r.value = m->vals[s - 1];
    m->alive[s - 1] = false; m->slots[slot] = -1; m->len--;
    return r;
}}
static {keys} {m}_keys({m} m) {{
    {keys} out = {{0}};
    for (int64_t i = 0; i < m.n; i++) if (m.alive[i]) {keys}_push(&out, m.keys[i]);
    return out;
}}
static {vals} {m}_values({m} m) {{
    {vals} out = {{0}};
    for (int64_t i = 0; i < m.n; i++) if (m.alive[i]) {vals}_push(&out, {each});
    return out;
}}
"
        );
        self.out.push_str(&text);
    }

    /// Helpers for standard library functions that build Lu values.
    fn std_helpers(&mut self) {
        let list = c_type(&Ty::List(Box::new(Ty::Str)));
        let text = format!(
            "static {list} lu_os_args(void) {{
    {list} out = {{0}};
    for (int i = 1; i < lu_argc; i++) {list}_push(&out, (lu_str){{(const uint8_t *)lu_argv[i], (int64_t)strlen(lu_argv[i])}});
    return out;
}}
"
        );
        self.out.push_str(&text);
    }

    fn string_split(&mut self) {
        let list = c_type(&Ty::List(Box::new(Ty::Str)));
        let text = format!(
            "static lu_str lu_str_list_join({list} parts, lu_str sep) {{
    int64_t total = 0;
    for (int64_t i = 0; i < parts.len; i++) total += parts.ptr[i].len + (i > 0 ? sep.len : 0);
    uint8_t *buf = lu_alloc(total);
    int64_t at = 0;
    for (int64_t i = 0; i < parts.len; i++) {{
        if (i > 0 && sep.len > 0) {{ memcpy(buf + at, sep.ptr, (size_t)sep.len); at += sep.len; }}
        if (parts.ptr[i].len > 0) {{ memcpy(buf + at, parts.ptr[i].ptr, (size_t)parts.ptr[i].len); at += parts.ptr[i].len; }}
    }}
    return (lu_str){{buf, total}};
}}
static {list} lu_str_split(lu_str s, lu_str sep, int64_t line) {{
    if (sep.len == 0) lu_panic(\"split: the separator is empty\", line);
    {list} out = {{0}};
    int64_t start = 0;
    for (int64_t i = 0; i + sep.len <= s.len;) {{
        if (memcmp(s.ptr + i, sep.ptr, (size_t)sep.len) == 0) {{
            {list}_push(&out, (lu_str){{s.ptr + start, i - start}});
            i += sep.len;
            start = i;
        }} else {{
            i++;
        }}
    }}
    {list}_push(&out, (lu_str){{s.len > 0 ? s.ptr + start : s.ptr, s.len - start}});
    return out;
}}
"
        );
        self.out.push_str(&text);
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
        let saved_out = std::mem::take(&mut self.out);
        self.function_body(f);
        let body = std::mem::replace(&mut self.out, saved_out);
        let lifted = std::mem::take(&mut self.lifted);
        self.out.push_str(&lifted);
        self.out.push_str(&body);
    }

    fn function_body(&mut self, f: &FnDecl) {
        self.scopes.push(HashMap::new());
        let proto = self.prototype(f, true);
        self.current_ret = match &f.receiver {
            None => self.info.fns[&f.name].ret.clone(),
            Some(r) => {
                let type_name = self.resolve(&r.ty).type_name().unwrap().to_string();
                self.info.methods[&(type_name, f.name.clone())].sig.ret.clone()
            }
        };
        self.line(&format!("{proto} {{"));
        self.indent += 1;
        self.stmts(&f.body.stmts);
        if self.current_ret.is_unit_result() {
            // Reaching the end of a `-> !` function is a success.
            let ok = self.ok_unit();
            self.line(&format!("return {ok};"));
        }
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
                    None => self.info.final_ty(value).clone(),
                };
                if name == "_" || !has_value(&ty) {
                    self.line(&format!("(void)({value_c});"));
                } else {
                    let c_name = self.declare(name, false);
                    self.line(&format!("{} {c_name} = {value_c};", c_type(&ty)));
                }
            }
            Stmt::Assign { target, op, value } => self.assign(target, *op, value),
            Stmt::Expr(e) => self.discard(e),
            Stmt::Return(Some(v), _) => {
                let c = self.expr(v);
                if has_value(self.info.final_ty(v)) {
                    self.line(&format!("return {c};"));
                } else {
                    self.line(&format!("{c};"));
                }
            }
            Stmt::Return(None, _) => {
                if self.current_ret.is_unit_result() {
                    let ok = self.ok_unit();
                    self.line(&format!("return {ok};"));
                } else {
                    self.line("return;");
                }
            }
            Stmt::Break(_) => self.line("break;"),
            Stmt::Continue(_) => self.line("continue;"),
            Stmt::For(f) => self.for_stmt(f),
        }
    }

    fn assign(&mut self, target: &Expr, op: AssignOp, value: &Expr) {
        let line = self.src_line(value.span.start);
        let value_c = self.expr(value);
        let target_ty = self.info.ty(target).clone();
        let combine = |current: &str, v: &str| match op {
            AssignOp::Set => v.to_string(),
            AssignOp::Add if target_ty == Ty::Str => format!("lu_str_concat({current}, {v})"),
            AssignOp::Add => format!("lu_add({current}, {v}, {line})"),
            AssignOp::Sub => format!("lu_sub({current}, {v}, {line})"),
            AssignOp::Mul => format!("lu_mul({current}, {v}, {line})"),
            AssignOp::Div => format!("lu_div({current}, {v}, {line})"),
            AssignOp::Rem => format!("lu_rem({current}, {v}, {line})"),
        };
        if contains_index(target) {
            // Evaluate the value, then the place, exactly once each.
            let tv = self.fresh("t_value");
            let tp = self.fresh("t_place");
            let place = self.place(target);
            let rhs = combine(&format!("*{tp}"), &tv);
            let vt = c_type(self.info.final_ty(value));
            let pt = c_type(&target_ty);
            self.line(&format!("{{ {vt} {tv} = {value_c}; {pt} *{tp} = &{place}; *{tp} = {rhs}; }}"));
        } else {
            let place = self.place(target);
            let rhs = combine(&place, &value_c);
            self.line(&format!("{place} = {rhs};"));
        }
    }

    /// Emits an expression whose value is not used.
    fn discard(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::If { .. } => self.if_stmt(e, false),
            ExprKind::Or { .. } => {
                self.line("{");
                self.indent += 1;
                self.or_lines(e, None);
                self.indent -= 1;
                self.line("}");
            }
            ExprKind::TryCatch { .. } => {
                self.line("{");
                self.indent += 1;
                self.try_lines(e, None);
                self.indent -= 1;
                self.line("}");
            }
            ExprKind::Match { .. } => {
                self.line("{");
                self.indent += 1;
                self.match_chain(e, None);
                self.indent -= 1;
                self.line("}");
            }
            _ => {
                let c = self.expr(e);
                if has_value(self.info.final_ty(e)) {
                    self.line(&format!("(void)({c});"));
                } else {
                    self.line(&format!("{c};"));
                }
            }
        }
    }

    /// Opens an `if`. For `if let`, it first opens a C block holding the
    /// optional in a temporary, and declares the binding (in a new scope the
    /// caller pops) at the start of the `then` block. Returns whether it did.
    fn open_if(&mut self, expr: &Expr) -> bool {
        let ExprKind::If { binding, cond, .. } = &expr.kind else { unreachable!() };
        let cond_c = self.expr(cond);
        match binding {
            None => {
                self.line(&format!("if ({cond_c}) {{"));
                false
            }
            Some((name, _)) => {
                let opt_ty = self.info.ty(cond).clone();
                let Ty::Optional(inner) = &opt_ty else { unreachable!() };
                let t = self.fresh("t_opt");
                self.line("{");
                self.indent += 1;
                self.line(&format!("{} {t} = {cond_c};", c_type(&opt_ty)));
                self.line(&format!("if ({t}.some) {{"));
                self.scopes.push(HashMap::new());
                if name != "_" {
                    let c_name = self.declare(name, false);
                    self.line(&format!("    {} {c_name} = {t}.value;", c_type(inner)));
                }
                true
            }
        }
    }

    fn if_stmt(&mut self, expr: &Expr, is_else_if: bool) {
        let ExprKind::If { then, otherwise, .. } = &expr.kind else { unreachable!() };
        if is_else_if {
            // Continues the line opened by the previous `} else`.
            self.out.truncate(self.out.trim_end_matches('\n').len());
            self.out.push(' ');
            let saved = std::mem::replace(&mut self.indent, 0);
            let cond_c = {
                let ExprKind::If { cond, .. } = &expr.kind else { unreachable!() };
                self.expr(cond)
            };
            self.line(&format!("if ({cond_c}) {{"));
            self.indent = saved;
        }
        let is_let = if is_else_if { false } else { self.open_if(expr) };
        self.block(then);
        if is_let {
            self.scopes.pop();
        }
        match otherwise.as_deref() {
            None => self.line("}"),
            Some(Else::Block(b)) => {
                self.line("} else {");
                self.block(b);
                self.line("}");
            }
            Some(Else::If(e)) => {
                if matches!(&e.kind, ExprKind::If { binding: Some(_), .. }) {
                    // An `if let` needs its own block for the temporary.
                    self.line("} else {");
                    self.indent += 1;
                    self.if_stmt(e, false);
                    self.indent -= 1;
                    self.line("}");
                } else {
                    self.line("} else");
                    self.if_stmt(e, true);
                }
            }
        }
        if is_let {
            self.indent -= 1;
            self.line("}");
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
            ForKind::Each { var, iter, .. } if matches!(self.info.ty(iter), Ty::Handle(..)) => {
                // Receives until the channel is closed.
                let Ty::Handle(_, item) = self.info.ty(iter).clone() else { unreachable!() };
                let chan = self.expr(iter);
                let t_chan = self.fresh("t_chan");
                self.line("{");
                self.indent += 1;
                self.line(&format!("lu_chan *{t_chan} = {chan};"));
                self.line("for (;;) {");
                self.scopes.push(HashMap::new());
                let x = self.declare(var, false);
                self.line(&format!("    {} {x};", c_type(&item)));
                self.line(&format!("    if (!lu_chan_recv({t_chan}, &{x})) break;"));
                self.block(&f.body);
                self.scopes.pop();
                self.line("}");
                self.indent -= 1;
                self.line("}");
            }
            ForKind::Each { var, iter, .. } => {
                let list_ty = self.info.ty(iter).clone();
                let Ty::List(item) = &list_ty else { unreachable!() };
                let iter_c = self.expr(iter);
                let t_list = self.fresh("t_list");
                let t_i = self.fresh("t_i");
                self.line("{");
                self.indent += 1;
                self.line(&format!("{} {t_list} = {iter_c};", c_type(&list_ty)));
                self.line(&format!("for (int64_t {t_i} = 0; {t_i} < {t_list}.len; {t_i}++) {{"));
                self.scopes.push(HashMap::new());
                let x = self.declare(var, false);
                self.line(&format!("    {} {x} = {t_list}.ptr[{t_i}];", c_type(item)));
                self.block(&f.body);
                self.scopes.pop();
                self.line("}");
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
            let ty = self.info.final_ty(e).clone();
            let tmp = self.fresh("t");
            let _ = write!(prelude, "{} {tmp} = {c}; ", c_type(&ty));
            names.push(tmp);
        }
        (prelude, names)
    }

    /// Generates call operands: `mut` ones as addresses of places, the rest
    /// in source order.
    fn call_operands(&mut self, operands: &[(bool, &Expr)]) -> (String, Vec<String>) {
        // A `mut` place with an index can panic, so it must be evaluated in order too.
        let ordered = operands.len() > 1
            && operands.iter().any(|(m, e)| if *m { contains_index(e) } else { has_effects(e) });
        if ordered {
            let mut prelude = String::new();
            let mut cs = Vec::new();
            for (is_mut, expr) in operands {
                let tmp = self.fresh("t");
                let ty = c_type(self.info.final_ty(expr));
                if *is_mut {
                    let place = self.place(expr);
                    let _ = write!(prelude, "{ty} *{tmp} = &{place}; ");
                } else {
                    let value = self.expr(expr);
                    let _ = write!(prelude, "{ty} {tmp} = {value}; ");
                }
                cs.push(tmp);
            }
            return (prelude, cs);
        }
        let by_value: Vec<&Expr> = operands.iter().filter(|(m, _)| !m).map(|(_, e)| *e).collect();
        let (prelude, mut values) = self.sequenced(&by_value);
        values.reverse();
        let mut cs = Vec::new();
        for (is_mut, expr) in operands {
            if *is_mut {
                cs.push(format!("&{}", self.place(expr)));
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

    /// An lvalue for a checked place (`x`, `p.field`, `list[i]`, ...).
    fn place(&mut self, expr: &Expr) -> String {
        match &expr.kind {
            ExprKind::Field(base, field, _) => format!("({}).f_{field}", self.place(base)),
            ExprKind::Index(base, index) => {
                let list = c_type(self.info.ty(base));
                let line = self.src_line(expr.span.start);
                let base_c = self.place(base);
                let index_c = self.expr(index);
                format!("(*{list}_at(&{base_c}, {index_c}, {line}))")
            }
            _ => self.expr(expr),
        }
    }

    fn expr(&mut self, expr: &Expr) -> String {
        let c = self.raw_expr(expr);
        match self.info.coercions.get(&expr.id) {
            Some(Coercion::Some(opt)) => format!("(({}){{true, {c}}})", c_type(opt)),
            Some(Coercion::Ok(result)) => format!("(({}){{.ok = true, .value = {c}}})", c_type(result)),
            Some(Coercion::Err(result)) => format!("(({}){{.ok = false, .err = {c}}})", c_type(result)),
            Some(coercion @ (Coercion::Dyn(_) | Coercion::DynSome(_) | Coercion::DynOk(_) | Coercion::DynErr(_))) => {
                let iface = coercion.iface().unwrap();
                let source = self.info.ty(expr).clone();
                let s = c_type(&source);
                let t = self.fresh("t_box");
                let boxed = format!("({}){{{t}, &{}}}", c_type(iface), vtable_name(iface, &source));
                let value = match coercion {
                    Coercion::DynSome(opt) => format!("({}){{true, {boxed}}}", c_type(opt)),
                    Coercion::DynOk(result) => format!("({}){{.ok = true, .value = {boxed}}}", c_type(result)),
                    Coercion::DynErr(result) => format!("({}){{.ok = false, .err = {boxed}}}", c_type(result)),
                    _ => boxed,
                };
                format!("({{ {s} *{t} = lu_alloc(sizeof *{t}); *{t} = {c}; {value}; }})")
            }
            Some(Coercion::OkSome(result)) => {
                let Ty::Result(opt, _) = result else { unreachable!() };
                format!("(({}){{.ok = true, .value = (({}){{true, {c}}})}})", c_type(result), c_type(opt))
            }
            None => c,
        }
    }

    fn raw_expr(&mut self, expr: &Expr) -> String {
        let line = self.src_line(expr.span.start);
        match &expr.kind {
            ExprKind::TypePath(..) => unreachable!("type paths are expanded before code generation"),
            ExprKind::Int(v) => int_literal(*v),
            ExprKind::Bool(b) => b.to_string(),
            ExprKind::Str(segments) => self.string(segments),
            ExprKind::None => format!("(({}){{0}})", c_type(self.info.ty(expr))),
            ExprKind::Map(entries) => {
                let map_ty = self.info.ty(expr).clone();
                let m = c_type(&map_ty);
                let operands: Vec<&Expr> = entries.iter().flat_map(|(k, v)| [k, v]).collect();
                let (prelude, cs) = self.sequenced(&operands);
                let t = self.fresh("t_map");
                let mut body = format!("({{ {prelude}{m} {t} = {{0}}; ");
                for pair in cs.chunks(2) {
                    let _ = write!(body, "{m}_set(&{t}, {}, {}); ", pair[0], pair[1]);
                }
                let _ = write!(body, "{t}; }})");
                body
            }
            ExprKind::Propagate(inner) => self.propagate(inner),
            ExprKind::Or { .. } => self.or_expr(expr),
            ExprKind::TryCatch { .. } => self.try_expr(expr),
            ExprKind::List(items) => {
                let list_ty = self.info.ty(expr).clone();
                let Ty::List(item) = &list_ty else { unreachable!() };
                if items.is_empty() {
                    return format!("(({}){{0}})", c_type(&list_ty));
                }
                let refs: Vec<&Expr> = items.iter().collect();
                let (prelude, cs) = self.sequenced(&refs);
                let t = self.fresh("t_items");
                let l = c_type(&list_ty);
                format!(
                    "({{ {prelude}{} {t}[] = {{{}}}; {l}_from({}, {t}); }})",
                    c_type(item),
                    cs.join(", "),
                    items.len()
                )
            }
            ExprKind::Ident(name) if self.info.fn_refs.contains(&expr.id) => self.fn_ref(name),
            ExprKind::Ident(name) => match self.lookup(name) {
                Some(local) if local.is_ptr => format!("(*{})", local.c_name),
                Some(local) => local.c_name.clone(),
                None => format!("lu_c_{name}"),
            },
            ExprKind::Closure(c) => self.closure(expr, c, self.info.ty(expr).clone()),
            ExprKind::Spawn(c) => self.spawn(expr, c),
            ExprKind::ChanNew { item, cap } => {
                let cap = cap.as_ref().map_or("0".to_string(), |c| self.expr(c));
                format!("lu_chan_new({cap}, sizeof({}), {line})", c_type(&self.resolve(item)))
            }
            ExprKind::Send { chan, value } => {
                let item = self.info.final_ty(value).clone();
                let (c, v) = (self.expr(chan), self.expr(value));
                let (tc, tv) = (self.fresh("t_chan"), self.fresh("t_val"));
                format!("({{ lu_chan *{tc} = {c}; {} {tv} = {v}; lu_chan_send({tc}, &{tv}, {line}); }})", c_type(&item))
            }
            ExprKind::Recv(chan) => {
                let Ty::Handle(_, item) = self.info.ty(chan).clone() else { unreachable!() };
                let opt = c_type(&Ty::Optional(item.clone()));
                let c = self.expr(chan);
                let (t, r) = (self.fresh("t_val"), self.fresh("t_recv"));
                format!("({{ {} {t}; {opt} {r} = {{0}}; if (lu_chan_recv({c}, &{t})) {{ {r}.some = true; {r}.value = {t}; }} {r}; }})", c_type(&item))
            }
            ExprKind::Scope(body) => {
                let sc = self.fresh("t_scope");
                self.flatten(|g| {
                    g.line(&format!("lu_scope {sc} = {{0}};"));
                    g.task_scopes.push(sc.clone());
                    g.block(body);
                    g.task_scopes.pop();
                    g.line(&format!("lu_scope_wait(&{sc});"));
                })
            }
            ExprKind::Select(arms) => self.select(arms, line),
            ExprKind::Unary(UnOp::Neg, e) => format!("lu_neg({}, {line})", self.expr(e)),
            ExprKind::Unary(UnOp::Not, e) => format!("(!{})", self.expr(e)),
            ExprKind::Binary(op, l, r) => self.binary(expr, *op, l, r, line),
            ExprKind::Call { callee, args, .. } if self.info.fn_calls.contains_key(&expr.id) => {
                let value = match self.lookup(callee) {
                    Some(local) if local.is_ptr => format!("(*{})", local.c_name),
                    Some(local) => local.c_name.clone(),
                    None => unreachable!("function values are local variables"),
                };
                let fn_ty = self.info.fn_calls[&expr.id].clone();
                self.value_call(&fn_ty, value, args)
            }
            ExprKind::Call { args, .. } if self.info.json_calls.contains_key(&expr.id) => self.json_call(expr, args),
            ExprKind::Call { callee, args, .. } if callee == "ai__caps_push" => {
                let (fname, caps) = (self.expr(&args[0].expr), self.expr(&args[1].expr));
                let (t, l) = (self.fresh("t_fn"), self.fresh("t_caps"));
                format!("({{ lu_str {t} = {fname}; {} {l} = {caps}; lu_caps_push({t}, {l}.ptr, {l}.len); }})", c_type(&Ty::List(Box::new(Ty::Str))))
            }
            ExprKind::Call { callee, .. } if callee == "ai__caps_pop" => "lu_caps_pop()".to_string(),
            ExprKind::Call { callee, args, .. }
                if matches!(callee.as_str(), "Mutex" | "Shared" | "Atomic") && !self.info.fns.contains_key(callee) =>
            {
                self.handle_new(expr, args)
            }
            ExprKind::Call { callee, args, .. } => self.call(callee, args, line),
            ExprKind::Field(base, field, _) => match self.info.variant_refs.get(&expr.id) {
                Some((enum_name, index)) => {
                    let variant = &self.info.enums[enum_name].variants[*index].name;
                    format!("{}()", ctor_name(enum_name, variant))
                }
                None => format!("({}).f_{field}", self.expr(base)),
            },
            ExprKind::Index(base, index) => {
                let list = c_type(self.info.ty(base));
                let (prelude, cs) = self.sequenced(&[base, index]);
                Self::wrap(prelude, format!("{list}_get({}, {}, {line})", cs[0], cs[1]))
            }
            ExprKind::MethodCall { receiver, method, args, .. } => self.method_call(expr, receiver, method, args, line),
            ExprKind::StructLit { name, fields, .. } => {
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

    fn method_call(&mut self, expr: &Expr, receiver: &Expr, method: &str, args: &[Arg], line: u64) -> String {
        if self.info.field_calls.contains(&expr.id) {
            let Ty::Struct(s, _) = self.info.ty(receiver) else { unreachable!() };
            let fn_ty = self.info.structs[s].field(method).unwrap().clone();
            let value = format!("({}).f_{method}", self.expr(receiver));
            return self.value_call(&fn_ty, value, args);
        }
        if let (Ty::Handle(Handle::Mutex | Handle::Shared, _), "with") = (self.info.ty(receiver), method) {
            let recv_ty = self.info.ty(receiver).clone();
            let result = self.info.ty(expr).clone();
            let operands: Vec<(bool, &Expr)> = vec![(false, receiver), (false, &args[0].expr)];
            let (prelude, cs) = self.call_operands(&operands);
            let body = self.handle_with(&recv_ty, &result, &cs, line);
            return Self::wrap(prelude, body);
        }
        if let (Ty::List(item), "map") = (self.info.ty(receiver).clone(), method) {
            let result = self.info.ty(expr).clone();
            let operands: Vec<(bool, &Expr)> = vec![(false, receiver), (false, &args[0].expr)];
            let (prelude, cs) = self.call_operands(&operands);
            let body = self.list_loop(&item, "map", &result, &cs);
            return Self::wrap(prelude, body);
        }
        if let Ty::Iface(iface, _) = self.info.ty(receiver).clone() {
            if method != "clone" {
                return self.dynamic_call(&iface, receiver, method, args);
            }
        }
        if self.info.module_calls.contains(&expr.id) {
            let ExprKind::Ident(module) = &receiver.kind else { unreachable!() };
            let operands: Vec<(bool, &Expr)> = args.iter().map(|a| (false, &a.expr)).collect();
            let (prelude, cs) = self.call_operands(&operands);
            let body = self.module_call(module, method, &cs);
            return Self::wrap(prelude, body);
        }
        if let Some((enum_name, index)) = self.info.variant_refs.get(&expr.id) {
            let variant = self.info.enums[enum_name].variants[*index].name.clone();
            let enum_name = enum_name.clone();
            let operands: Vec<(bool, &Expr)> = args.iter().map(|a| (false, &a.expr)).collect();
            let (prelude, cs) = self.call_operands(&operands);
            return Self::wrap(prelude, format!("{}({})", ctor_name(&enum_name, &variant), cs.join(", ")));
        }
        let recv_ty = self.info.ty(receiver).clone();
        let user = recv_ty
            .type_name()
            .and_then(|n| self.info.methods.get(&(n.to_string(), method.to_string())))
            .cloned();
        let sig = user.clone().or_else(|| builtin_method(&recv_ty, method)).expect("checked method");
        let mut operands: Vec<(bool, &Expr)> = vec![(sig.recv_mode == Mode::Mut, receiver)];
        operands.extend(args.iter().map(|a| (a.mut_mark, &a.expr)));
        let (prelude, cs) = self.call_operands(&operands);
        let body = if user.is_some() {
            let type_name = recv_ty.type_name().unwrap();
            format!("{}({})", method_name(type_name, method), cs.join(", "))
        } else {
            self.builtin_method_call(&recv_ty, method, &cs, line)
        };
        Self::wrap(prelude, body)
    }

    /// `xs.map(f)`, `filter`, `find`, `any` and `all`: a loop calling `f` on
    /// each item. `cs` holds the list and the function; `result` is the type
    /// of `map`'s result (or the list type).
    fn list_loop(&mut self, item: &Ty, method: &str, result: &Ty, cs: &[String]) -> String {
        let list = c_type(&Ty::List(Box::new(item.clone())));
        let f_ty = match method {
            "map" => {
                let Ty::List(out_item) = result else { unreachable!() };
                Ty::Fn(vec![(Mode::Read, item.clone())], out_item.clone())
            }
            _ => Ty::Fn(vec![(Mode::Read, item.clone())], Box::new(Ty::Bool)),
        };
        let (l, f, i, r) = (self.fresh("t_l"), self.fresh("t_f"), self.fresh("t_i"), self.fresh("t_r"));
        let head = format!("{list} {l} = {}; {} {f} = {}; ", cs[0], c_type(&f_ty), cs[1]);
        let each = format!("for (int64_t {i} = 0; {i} < {l}.len; {i}++)");
        let call = format!("{f}.call({f}.env, {l}.ptr[{i}])");
        let copy = clone_expr(item, &format!("{l}.ptr[{i}]"));
        match method {
            "map" => {
                let out = c_type(result);
                format!("({{ {head}{out} {r} = {{0}}; {each} {{ {out}_push(&{r}, {call}); }} {r}; }})")
            }
            "filter" => format!("({{ {head}{list} {r} = {{0}}; {each} {{ if ({call}) {list}_push(&{r}, {copy}); }} {r}; }})"),
            "find" => {
                let opt = c_type(&Ty::Optional(Box::new(item.clone())));
                format!("({{ {head}{opt} {r} = {{0}}; {each} {{ if ({call}) {{ {r} = ({opt}){{true, {copy}}}; break; }} }} {r}; }})")
            }
            "any" => format!("({{ {head}bool {r} = false; {each} {{ if ({call}) {{ {r} = true; break; }} }} {r}; }})"),
            "all" => format!("({{ {head}bool {r} = true; {each} {{ if (!{call}) {{ {r} = false; break; }} }} {r}; }})"),
            _ => unreachable!(),
        }
    }

    /// A call of a function value: the function first, then the arguments
    /// in order: `({ F t = f; t.call(t.env, args); })`.
    fn value_call(&mut self, fn_ty: &Ty, value: String, args: &[Arg]) -> String {
        let t = self.fresh("t_fn");
        let head = format!("{} {t} = {value}; ", c_type(fn_ty));
        let operands: Vec<(bool, &Expr)> = args.iter().map(|a| (a.mut_mark, &a.expr)).collect();
        let (prelude, cs) = self.call_operands(&operands);
        let mut call_args = vec![format!("{t}.env")];
        call_args.extend(cs);
        format!("({{ {head}{prelude}{t}.call({}); }})", call_args.join(", "))
    }

    /// A named function used as a value: `{NULL, adapter}`.
    fn fn_ref(&mut self, name: &str) -> String {
        let sig = self.info.fns[name].clone();
        let ty = Ty::Fn(sig.params.iter().map(|(_, m, t)| (*m, t.clone())).collect(), Box::new(sig.ret.clone()));
        let thunk = format!("lu_ref_{name}");
        if self.fn_ref_thunks.insert(name.to_string()) {
            let mut params = vec!["void *env".to_string()];
            let mut args = Vec::new();
            for (i, (_, m, t)) in sig.params.iter().enumerate() {
                params.push(c_param(*m, t, &format!("a{i}")));
                args.push(format!("a{i}"));
            }
            let call = format!("lu_fn_{name}({})", args.join(", "));
            let body = if has_value(&sig.ret) { format!("(void)env; return {call};") } else { format!("(void)env; {call};") };
            let _ = writeln!(self.lifted, "static {} {thunk}({}) {{ {body} }}", c_type(&sig.ret), params.join(", "));
        }
        format!("(({}){{NULL, {thunk}}})", c_type(&ty))
    }

    /// A closure literal: its function (and environment struct) are lifted
    /// before the enclosing function; the value points to its captures.
    /// `fn_ty` is the closure's function type.
    fn closure(&mut self, expr: &Expr, c: &Closure, fn_ty: Ty) -> String {
        let all: &'a Info = self.info;
        let info: &ClosureInfo = &all.closures[&expr.id];
        let n = self.fresh("closure");
        let env = format!("lu_env_{n}");
        let fn_name = format!("lu_{n}");

        // The environment: the capability frames it was created under, and
        // pointers to the captured variables, or copies of them.
        {
            let fields: Vec<String> = info
                .captures
                .iter()
                .zip(&info.by_ref)
                .enumerate()
                .map(|(i, ((_, t), by_ref))| format!("{}{}c{i};", c_type(t), if *by_ref { " *" } else { " " }))
                .collect();
            let _ = writeln!(self.lifted, "struct {env} {{ lu_caps *caps; {} }};", fields.join(" "));
        }

        // The function, generated with fresh state; nested closures land in `lifted` first.
        let saved_out = std::mem::take(&mut self.out);
        let saved_indent = std::mem::replace(&mut self.indent, 0);
        let saved_scopes = std::mem::take(&mut self.scopes);
        let saved_ret = std::mem::replace(&mut self.current_ret, info.ret.clone());
        let saved_try = std::mem::take(&mut self.try_stack);
        let saved_task_scopes = std::mem::take(&mut self.task_scopes);
        let mut scope = HashMap::new();
        for (i, ((name, _), by_ref)) in info.captures.iter().zip(&info.by_ref).enumerate() {
            scope.insert(name.clone(), CLocal { c_name: format!("env->c{i}"), is_ptr: *by_ref });
        }
        self.scopes.push(scope);
        self.scopes.push(HashMap::new());
        let mut params = vec!["void *env_".to_string()];
        for (name, mode, ty) in &info.params {
            let local = self.declare(name, *mode == Mode::Mut);
            params.push(c_param(*mode, ty, &local));
        }
        self.line(&format!("static {} {fn_name}_body({}) {{", c_type(&info.ret), params.join(", ")));
        self.indent += 1;
        if info.captures.is_empty() {
            self.line("(void)env_;");
        } else {
            self.line(&format!("struct {env} *env = env_;"));
        }
        self.stmts(&c.body.stmts);
        if info.ret.is_unit_result() {
            let ok = self.ok_unit();
            self.line(&format!("return {ok};"));
        }
        self.indent -= 1;
        self.line("}");
        // The closure runs within the capabilities of where it was created,
        // wherever it is called.
        let mut wrapper_params = vec!["void *env_".to_string()];
        let mut args = vec!["env_".to_string()];
        for (i, (_, mode, ty)) in info.params.iter().enumerate() {
            wrapper_params.push(c_param(*mode, ty, &format!("a{i}")));
            args.push(format!("a{i}"));
        }
        let call = format!("{fn_name}_body({})", args.join(", "));
        let ret = c_type(&info.ret);
        let (keep, give) = if has_value(&info.ret) { (format!("{ret} t_r = "), "return t_r; ") } else { (String::new(), "") };
        self.line(&format!(
            "static {ret} {fn_name}({}) {{ lu_caps *t_saved = lu_caps_top; lu_caps_enter(((struct {env} *)env_)->caps); {keep}{call}; lu_caps_top = t_saved; {give}}}",
            wrapper_params.join(", ")
        ));
        let function = std::mem::replace(&mut self.out, saved_out);
        self.lifted.push_str(&function);
        self.indent = saved_indent;
        self.scopes = saved_scopes;
        self.current_ret = saved_ret;
        self.try_stack = saved_try;
        self.task_scopes = saved_task_scopes;

        // The value.
        let fn_c = c_type(&fn_ty);
        let captured: Vec<(String, bool)> = info
            .captures
            .iter()
            .map(|(name, _)| {
                let local = self.lookup(name).expect("captured variable in scope");
                (local.c_name.clone(), local.is_ptr)
            })
            .collect();
        if info.escaping {
            // On the heap: copies (an escaping closure), values moved into a
            // task, or what a task of a `scope` borrows.
            let e = self.fresh("t_env");
            let mut init = format!("struct {env} *{e} = lu_alloc(sizeof *{e}); {e}->caps = lu_caps_top; ");
            for (i, (((c_name, is_ptr), (_, ty)), by_ref)) in captured.iter().zip(&info.captures).zip(&info.by_ref).enumerate() {
                let init_value = if *by_ref {
                    if *is_ptr { c_name.clone() } else { format!("&{c_name}") }
                } else {
                    let value = if *is_ptr { format!("(*{c_name})") } else { c_name.clone() };
                    if info.task { value } else { clone_expr(ty, &value) }
                };
                let _ = write!(init, "{e}->c{i} = {init_value}; ");
            }
            format!("({{ {init}({fn_c}){{{e}, {fn_name}}}; }})")
        } else {
            let mut fields = vec!["lu_caps_top".to_string()];
            fields.extend(captured.iter().map(|(c_name, is_ptr)| if *is_ptr { c_name.clone() } else { format!("&{c_name}") }));
            format!("(({fn_c}){{&(struct {env}){{{}}}, {fn_name}}})", fields.join(", "))
        }
    }

    /// The JSON built-ins (see `JsonOp`).
    fn json_call(&mut self, expr: &Expr, args: &[Arg]) -> String {
        let (op, ty) = self.info.json_calls[&expr.id].clone();
        let arg = args.first().map(|a| self.expr(&a.expr));
        let key = type_key(&ty);
        let schema = |g: &Self| str_literal(&g.json_schema(&ty, &mut Vec::new()));
        let decode = |g: &mut Self, text: String| {
            let r = c_type(&Ty::fallible(ty.clone()));
            let (p, v) = (g.fresh("t_jp"), g.fresh("t_val"));
            // Checked as JSON first (with its nesting limited), then decoded.
            let (t, check) = (g.fresh("t_text"), g.fresh("t_jp"));
            format!(
                "({{ lu_str {t} = {text}; lu_jp {check} = lu_jp_new({t}); lu_jp {p} = lu_jp_new({t}); {} {v}; bool t_ok = lu_jp_skip(&{check}) && lu_jp_end(&{check}); if (!t_ok) {p} = {check}; else t_ok = lu_jdec_{key}(&{p}, &{v}) && lu_jp_end(&{p}); t_ok ? (({r}){{.ok = true, .value = {v}}}) : (({r}){{.ok = false, .err = lu_jp_error(&{p})}}); }})",
                c_type(&ty)
            )
        };
        match op {
            JsonOp::Encode => {
                let b = self.fresh("t_buf");
                format!("({{ lu_buf {b} = {{0}}; lu_jenc_{key}(&{b}, {}); lu_buf_str(&{b}); }})", arg.unwrap())
            }
            JsonOp::Decode => decode(self, arg.unwrap()),
            JsonOp::Schema => schema(self),
            JsonOp::Parse => {
                let r = c_type(&Ty::fallible(Ty::Json));
                let (s, p) = (self.fresh("t_text"), self.fresh("t_jp"));
                format!(
                    "({{ lu_str {s} = {}; lu_jp {p} = lu_jp_new({s}); bool t_ok = lu_jp_skip(&{p}) && lu_jp_end(&{p}); t_ok ? (({r}){{.ok = true, .value = {s}}}) : (({r}){{.ok = false, .err = lu_jp_error(&{p})}}); }})",
                    arg.unwrap()
                )
            }
            JsonOp::OutputSchema => {
                let opt = c_type(&Ty::Optional(Box::new(Ty::Json)));
                if ty == Ty::Str { format!("(({opt}){{0}})") } else { format!("(({opt}){{true, {}}})", schema(self)) }
            }
            JsonOp::Output if ty == Ty::Str => format!("(({}){{.ok = true, .value = {}}})", c_type(&Ty::fallible(Ty::Str)), arg.unwrap()),
            JsonOp::Output => decode(self, format!("lu_json_unfence({})", arg.unwrap())),
            JsonOp::CheckSchema => "((void)0)".to_string(),
        }
    }

    fn json_schema(&self, ty: &Ty, visiting: &mut Vec<String>) -> String {
        json_schema(self.info, ty, visiting)
    }

    /// Encoders and decoders for every type a JSON built-in converts.
    fn json_codecs(&mut self) {
        fn collect(info: &Info, ty: &Ty, out: &mut Vec<Ty>) {
            if out.contains(ty) {
                return;
            }
            out.push(ty.clone());
            match ty {
                Ty::List(t) | Ty::Optional(t) => collect(info, t, out),
                Ty::Map(_, v) => collect(info, v, out),
                Ty::Struct(name, _) => {
                    for (_, t) in &info.structs[name].fields {
                        collect(info, t, out);
                    }
                }
                _ => {}
            }
        }
        let info = self.info;
        let mut types = Vec::new();
        let mut calls: Vec<&(JsonOp, Ty)> = info.json_calls.values().collect();
        calls.sort_by_key(|(_, t)| type_key(t));
        for (op, ty) in calls {
            if matches!(op, JsonOp::Encode | JsonOp::Decode | JsonOp::Output) {
                collect(info, ty, &mut types);
            }
        }
        if types.is_empty() {
            return;
        }
        types.sort_by_key(type_key);
        let builtin = |t: &Ty| matches!(t, Ty::Int | Ty::Bool | Ty::Str);
        for ty in types.iter().filter(|t| !builtin(t)) {
            let (k, c) = (type_key(ty), c_type(ty));
            self.line(&format!("static void lu_jenc_{k}(lu_buf *b, {c} v);"));
            self.line(&format!("static bool lu_jdec_{k}(lu_jp *p, {c} *out);"));
        }
        for ty in types.iter().filter(|t| !builtin(t)) {
            let (k, c) = (type_key(ty), c_type(ty));
            let (enc, dec) = match ty {
                Ty::Json => ("lu_buf_raw(b, v);".to_string(), "return lu_jdec_raw(p, out);".to_string()),
                Ty::List(item) => {
                    let ik = type_key(item);
                    (
                        format!("lu_buf_cstr(b, \"[\"); for (int64_t i = 0; i < v.len; i++) {{ if (i > 0) lu_buf_cstr(b, \",\"); lu_jenc_{ik}(b, v.ptr[i]); }} lu_buf_cstr(b, \"]\");"),
                        format!(
                            "{c} r = {{0}}; if (!lu_jp_expect(p, '[', \"expected a list\")) return false; if (!lu_jp_eat(p, ']')) for (;;) {{ {} x; if (!lu_jdec_{ik}(p, &x)) return lu_jp_wrap(p, \"a list item\", (lu_str){{0}}); {c}_push(&r, x); if (lu_jp_eat(p, ']')) break; if (!lu_jp_expect(p, ',', \"expected `,` or `]`\")) return false; }} *out = r; return true;",
                            c_type(item)
                        ),
                    )
                }
                Ty::Optional(inner) => {
                    let ik = type_key(inner);
                    (
                        format!("if (v.some) lu_jenc_{ik}(b, v.value); else lu_buf_cstr(b, \"null\");"),
                        format!("if (lu_jp_null(p)) {{ *out = ({c}){{0}}; return true; }} {} x; if (!lu_jdec_{ik}(p, &x)) return false; *out = ({c}){{true, x}}; return true;", c_type(inner)),
                    )
                }
                Ty::Map(_, value) => {
                    let vk = type_key(value);
                    (
                        format!("bool first = true; lu_buf_cstr(b, \"{{\"); for (int64_t i = 0; i < v.n; i++) {{ if (!v.alive[i]) continue; if (!first) lu_buf_cstr(b, \",\"); first = false; lu_jenc_s(b, v.keys[i]); lu_buf_cstr(b, \":\"); lu_jenc_{vk}(b, v.vals[i]); }} lu_buf_cstr(b, \"}}\");"),
                        format!(
                            "{c} r = {{0}}; if (!lu_jp_expect(p, '{{', \"expected an object\")) return false; if (!lu_jp_eat(p, '}}')) for (;;) {{ lu_str k; {} x; if (!lu_jdec_s(p, &k) || !lu_jp_expect(p, ':', \"expected `:`\")) return false; if (!lu_jdec_{vk}(p, &x)) return lu_jp_wrap(p, \"key\", k); {c}_set(&r, k, x); if (lu_jp_eat(p, '}}')) break; if (!lu_jp_expect(p, ',', \"expected `,` or `}}`\")) return false; }} *out = r; return true;",
                            c_type(value)
                        ),
                    )
                }
                Ty::Enum(name, _) => {
                    let variants = &info.enums[name].variants;
                    let mut enc = String::from("switch (v.tag) {");
                    let mut dec = String::from("lu_str s; if (!lu_jdec_s(p, &s)) return false;");
                    let mut names = Vec::new();
                    for v in variants {
                        let lit = c_string(&v.name);
                        enc.push_str(&format!(" case {}: lu_buf_cstr(b, \"\\\"{lit}\\\"\"); break;", tag(name, &v.name)));
                        dec.push_str(&format!(
                            " if (s.len == {} && memcmp(s.ptr, \"{lit}\", {}) == 0) {{ *out = {}(); return true; }}",
                            v.name.len(),
                            v.name.len(),
                            ctor_name(name, &v.name)
                        ));
                        names.push(format!("`{}`", v.name));
                    }
                    enc.push_str(" }");
                    dec.push_str(&format!(" return lu_jp_fail(p, \"expected one of {}\");", c_string(&names.join(", "))));
                    (enc, dec)
                }
                Ty::Struct(name, _) => {
                    let s = &info.structs[name];
                    let mut enc = String::from("bool first = true; lu_buf_cstr(b, \"{\");");
                    let mut dec = format!("{c} r = {{0}}; bool seen[{}] = {{0}}; if (!lu_jp_expect(p, '{{', \"expected an object\")) return false; if (!lu_jp_eat(p, '}}')) for (;;) {{ lu_str k; if (!lu_jdec_s(p, &k) || !lu_jp_expect(p, ':', \"expected `:`\")) return false;", s.fields.len().max(1));
                    let mut missing = String::new();
                    for (i, (field, fty)) in s.fields.iter().enumerate() {
                        let key = json_key(field);
                        let fk = type_key(fty);
                        let quoted = c_string(&json_text(&key));
                        let put = format!("if (!first) lu_buf_cstr(b, \",\"); first = false; lu_buf_cstr(b, \"{quoted}:\"); lu_jenc_{fk}(b, v.f_{field});");
                        // A `none` field is left out.
                        if matches!(fty, Ty::Optional(_)) {
                            enc.push_str(&format!(" if (v.f_{field}.some) {{ {put} }}"));
                        } else {
                            enc.push_str(&format!(" {put}"));
                        }
                        dec.push_str(&format!(
                            " {}if (k.len == {} && memcmp(k.ptr, \"{}\", {}) == 0) {{ if (!lu_jdec_{fk}(p, &r.f_{field})) return lu_jp_wrap(p, \"field\", LU_STR(\"{}\", {})); seen[{i}] = true; }}",
                            if i == 0 { "" } else { "else " },
                            key.len(),
                            c_string(&key),
                            key.len(),
                            c_string(&key),
                            key.len()
                        ));
                        // Optional fields, lists and maps may be missing.
                        if !matches!(fty, Ty::Optional(_) | Ty::List(_) | Ty::Map(..)) {
                            missing.push_str(&format!(" if (!seen[{i}]) return lu_jp_fail(p, \"missing field `{}`\");", c_string(&key)));
                        }
                    }
                    enc.push_str(" lu_buf_cstr(b, \"}\");");
                    dec.push_str(&format!(
                        " {}{{ if (!lu_jp_skip(p)) return false; }} if (lu_jp_eat(p, '}}')) break; if (!lu_jp_expect(p, ',', \"expected `,` or `}}`\")) return false; }}{missing} *out = r; return true;",
                        if s.fields.is_empty() { "" } else { "else " }
                    ));
                    (enc, dec)
                }
                _ => unreachable!("checked JSON type {ty}"),
            };
            self.line(&format!("static void lu_jenc_{k}(lu_buf *b, {c} v) {{ {enc} }}"));
            self.line(&format!("static bool lu_jdec_{k}(lu_jp *p, {c} *out) {{ {dec} }}"));
        }
        self.line("");
    }

    /// `spawn { ... }`: starts a thread running the closure; in a `scope`,
    /// the scope will wait for it.
    fn spawn(&mut self, expr: &Expr, c: &Closure) -> String {
        let task_ty = self.info.ty(expr).clone();
        let Ty::Handle(_, result) = &task_ty else { unreachable!() };
        let body_ty = Ty::Fn(Vec::new(), result.clone());
        let body = self.closure(expr, c, body_ty.clone());
        let t = self.fresh("t_task");
        let task = c_type(&task_ty);
        let join = match self.task_scopes.last() {
            Some(sc) => format!("lu_scope_add(&{sc}, &{t}->done); "),
            None => String::new(),
        };
        format!(
            "({{ {} t_body = {body}; {task} {t} = lu_alloc(sizeof *{t}); {t}->done = false; {t}->body = t_body; {join}lu_task_start(lu_run_{}, {t}); {t}; }})",
            c_type(&body_ty),
            type_key(&task_ty)
        )
    }

    /// `select`: the channels and values first, in order, then `lu_select`
    /// picks a case, whose body runs.
    fn select(&mut self, arms: &[SelectArm], line: u64) -> String {
        self.flatten(|g| {
            let mut cases = Vec::new();
            let mut timeout = "-1".to_string();
            let mut after_body = None;
            let mut chosen = Vec::new(); // (case index, arm, received value and flag)
            for arm in arms {
                match &arm.kind {
                    SelectKind::Recv { chan, .. } => {
                        let Ty::Handle(_, item) = g.info.ty(chan).clone() else { unreachable!() };
                        let c = g.expr(chan);
                        let (tc, td, tok) = (g.fresh("t_chan"), g.fresh("t_val"), g.fresh("t_ok"));
                        g.line(&format!("lu_chan *{tc} = {c}; {} {td}; bool {tok} = false;", c_type(&item)));
                        cases.push(format!("{{false, {tc}, &{td}, &{tok}}}"));
                        chosen.push((arm, Some((item, td, tok))));
                    }
                    SelectKind::Send { chan, value } => {
                        let item = g.info.final_ty(value).clone();
                        let c = g.expr(chan);
                        let v = g.expr(value);
                        let (tc, tv) = (g.fresh("t_chan"), g.fresh("t_val"));
                        g.line(&format!("lu_chan *{tc} = {c}; {} {tv} = {v};", c_type(&item)));
                        cases.push(format!("{{true, {tc}, &{tv}, NULL}}"));
                        chosen.push((arm, None));
                    }
                    SelectKind::After(ms) => {
                        let t = g.fresh("t_ms");
                        let c = g.expr(ms);
                        g.line(&format!("int64_t {t} = {c};"));
                        timeout = format!("({t} < 0 ? 0 : {t})");
                        after_body = Some(arm);
                    }
                }
            }
            let (tcases, k) = (g.fresh("t_cases"), g.fresh("t_case"));
            let n = cases.len();
            if n > 0 {
                g.line(&format!("lu_case {tcases}[] = {{{}}};", cases.join(", ")));
            } else {
                g.line(&format!("lu_case *{tcases} = NULL;"));
            }
            g.line(&format!("int64_t {k} = lu_select({tcases}, {n}, {timeout}, {line});"));
            // An `if` chain, not a `switch`: `break` in a body leaves the enclosing loop.
            for (i, (arm, received)) in chosen.into_iter().enumerate() {
                g.line(&format!("{}if ({k} == {i}) {{", if i == 0 { "" } else { "else " }));
                g.indent += 1;
                g.scopes.push(HashMap::new());
                if let (SelectKind::Recv { binding: Some((name, _)), .. }, Some((item, td, tok))) = (&arm.kind, received) {
                    if name != "_" {
                        let opt = c_type(&Ty::Optional(item));
                        let x = g.declare(name, false);
                        g.line(&format!("{opt} {x} = {tok} ? ({opt}){{true, {td}}} : ({opt}){{0}};"));
                    }
                }
                g.arm_body(&arm.body);
                g.scopes.pop();
                g.indent -= 1;
                g.line("}");
            }
            if let Some(arm) = after_body {
                g.line(&format!("{}if ({k} == {n}) {{", if n == 0 { "" } else { "else " }));
                g.indent += 1;
                g.arm_body(&arm.body);
                g.indent -= 1;
                g.line("}");
            }
        })
    }

    fn arm_body(&mut self, body: &ArmBody) {
        match body {
            ArmBody::Expr(e) => self.discard(e),
            ArmBody::Block(b) => {
                self.indent -= 1;
                self.block(b);
                self.indent += 1;
            }
        }
    }

    /// `Mutex(value)`, `Shared(value)`, `Atomic(n)`.
    fn handle_new(&mut self, expr: &Expr, args: &[Arg]) -> String {
        let ty = self.info.ty(expr).clone();
        let value = self.expr(&args[0].expr);
        let t = self.fresh("t_handle");
        let c = c_type(&ty);
        match &ty {
            Ty::Handle(Handle::Atomic, _) => format!("lu_atomic_new({value})"),
            Ty::Handle(Handle::Mutex, _) => {
                format!("({{ {c} {t} = lu_alloc(sizeof *{t}); lu_mutex_init(&{t}->mu); {t}->value = {value}; {t}; }})")
            }
            _ => format!("({{ {c} {t} = lu_alloc(sizeof *{t}); {t}->value = {value}; {t}; }})"),
        }
    }

    /// Methods of handles; `cs[0]` is the handle.
    fn handle_method(&mut self, recv_ty: &Ty, method: &str, cs: &[String], line: u64) -> String {
        let Ty::Handle(h, inner) = recv_ty else { unreachable!() };
        let r = &cs[0];
        let c = c_type(recv_ty);
        let t = self.fresh("t_handle");
        let value = c_type(inner);
        match (h, method) {
            (Handle::Chan, "close") => format!("lu_chan_close({r}, {line})"),
            (Handle::Task, "wait") if has_value(inner) => format!("({{ {c} {t} = {r}; lu_task_join(&{t}->done); {t}->result; }})"),
            (Handle::Task, "wait") => format!("({{ {c} {t} = {r}; lu_task_join(&{t}->done); }})"),
            (Handle::Mutex, "get") => {
                let copy = clone_expr(inner, &format!("{t}->value"));
                format!("({{ {c} {t} = {r}; lu_mutex_lock(&{t}->mu, {line}); {value} t_v = {copy}; lu_mutex_unlock(&{t}->mu); t_v; }})")
            }
            (Handle::Mutex, "set") => {
                format!("({{ {c} {t} = {r}; {value} t_v = {}; lu_mutex_lock(&{t}->mu, {line}); {t}->value = t_v; lu_mutex_unlock(&{t}->mu); }})", cs[1])
            }
            (Handle::Shared, "get") => clone_expr(inner, &format!("({r})->value")),
            (Handle::Atomic, "get") => format!("__atomic_load_n(&({r})->value, __ATOMIC_SEQ_CST)"),
            (Handle::Atomic, "set") => format!("__atomic_store_n(&({r})->value, {}, __ATOMIC_SEQ_CST)", cs[1]),
            (Handle::Atomic, "add") => format!("lu_atomic_add({r}, {}, {line})", cs[1]),
            _ => unreachable!("checked handle method {method}"),
        }
    }

    /// `m.with(f)` and `s.with(f)`: `f` runs on the value, holding the lock
    /// of a `Mutex`. `cs` holds the handle and the function.
    fn handle_with(&mut self, recv_ty: &Ty, result: &Ty, cs: &[String], line: u64) -> String {
        let Ty::Handle(h, inner) = recv_ty else { unreachable!() };
        let c = c_type(recv_ty);
        let mode = if *h == Handle::Mutex { Mode::Mut } else { Mode::Read };
        let f_ty = Ty::Fn(vec![(mode, (**inner).clone())], Box::new(result.clone()));
        let (t, f) = (self.fresh("t_handle"), self.fresh("t_f"));
        let head = format!("{c} {t} = {}; {} {f} = {}; ", cs[0], c_type(&f_ty), cs[1]);
        let arg = if *h == Handle::Mutex { format!("&{t}->value") } else { format!("{t}->value") };
        let call = format!("{f}.call({f}.env, {arg})");
        let (lock, unlock) = if *h == Handle::Mutex {
            (format!("lu_mutex_lock(&{t}->mu, {line}); "), format!("lu_mutex_unlock(&{t}->mu); "))
        } else {
            (String::new(), String::new())
        };
        if has_value(result) {
            format!("({{ {head}{lock}{} t_r = {call}; {unlock}t_r; }})", c_type(result))
        } else {
            format!("({{ {head}{lock}{call}; {unlock}}})")
        }
    }

    /// A method call through an interface value: `t.vt->method(t.data, args)`.
    /// The interface value is copied, which shares the boxed value, so a `mut`
    /// method changes the value every copy sees (Lu moves values, so there is
    /// only one copy in a valid program).
    fn dynamic_call(&mut self, iface: &str, receiver: &Expr, method: &str, args: &[Arg]) -> String {
        let mut operands: Vec<(bool, &Expr)> = vec![(false, receiver)];
        operands.extend(args.iter().map(|a| (a.mut_mark, &a.expr)));
        let (prelude, cs) = self.call_operands(&operands);
        let t = self.fresh("t_dyn");
        let mut call_args = vec![format!("{t}.data")];
        call_args.extend(cs[1..].iter().cloned());
        format!(
            "({{ {prelude}Lu_{iface} {t} = {}; {t}.vt->m_{method}({}); }})",
            cs[0],
            call_args.join(", ")
        )
    }

    /// `cs[0]` is the receiver (an address for `mut` methods), then the arguments.
    fn builtin_method_call(&mut self, recv_ty: &Ty, method: &str, cs: &[String], line: u64) -> String {
        let r = &cs[0];
        let opt_int = c_type(&Ty::Optional(Box::new(Ty::Int)));
        if matches!(recv_ty, Ty::Handle(..)) && method != "clone" {
            return self.handle_method(recv_ty, method, cs, line);
        }
        match (recv_ty, method) {
            (_, "clone") => clone_expr(recv_ty, r),
            (Ty::List(_) | Ty::Str, "len") => format!("({r}).len"),
            (Ty::List(_) | Ty::Str, "is_empty") => format!("(({r}).len == 0)"),
            (Ty::List(_), "push") => format!("{}_push({r}, {})", c_type(recv_ty), cs[1]),
            (Ty::List(_), "pop") => format!("{}_pop({r})", c_type(recv_ty)),
            (Ty::List(_), "join") => format!("lu_str_list_join({r}, {})", cs[1]),
            (Ty::List(item), "filter" | "find" | "any" | "all") => self.list_loop(item, method, recv_ty, cs),
            (Ty::Str, "byte") => format!("lu_str_byte({r}, {}, {line})", cs[1]),
            (Ty::Str, "slice") => format!("lu_str_slice({r}, {}, {}, {line})", cs[1], cs[2]),
            (Ty::Str, "contains") => format!("lu_str_contains({r}, {})", cs[1]),
            (Ty::Str, "starts_with") => format!("lu_str_starts_with({r}, {})", cs[1]),
            (Ty::Str, "ends_with") => format!("lu_str_ends_with({r}, {})", cs[1]),
            (Ty::Str, "find") => {
                let t = self.fresh("t_found");
                format!("({{ int64_t {t} = lu_str_find({r}, {}); ({opt_int}){{{t} >= 0, {t}}}; }})", cs[1])
            }
            (Ty::Str, "split") => format!("lu_str_split({r}, {}, {line})", cs[1]),
            (Ty::Str, "trim") => format!("lu_str_trim({r})"),
            (Ty::Str, "repeat") => format!("lu_str_repeat({r}, {}, {line})", cs[1]),
            (Ty::Str, "parse_int") => {
                let t = self.fresh("t_parsed");
                format!("({{ int64_t {t} = 0; bool {t}_ok = lu_str_parse_int({r}, &{t}); ({opt_int}){{{t}_ok, {t}}}; }})")
            }
            (Ty::Optional(_), "is_some") => format!("({r}).some"),
            (Ty::Optional(_), "is_none") => format!("(!({r}).some)"),
            (Ty::ErrorT, "message") => format!("({r}).message"),
            (Ty::Json, "text") => r.to_string(),
            (Ty::Map(..), "len") => format!("({r}).len"),
            (Ty::Map(..), "is_empty") => format!("(({r}).len == 0)"),
            (Ty::Map(..), "get" | "has" | "keys" | "values") => {
                let args: Vec<&str> = cs.iter().map(String::as_str).collect();
                format!("{}_{method}({})", c_type(recv_ty), args.join(", "))
            }
            (Ty::Map(..), "set") => format!("{}_set({r}, {}, {})", c_type(recv_ty), cs[1], cs[2]),
            (Ty::Map(..), "remove") => format!("{}_remove({r}, {})", c_type(recv_ty), cs[1]),
            _ => unreachable!("unknown built-in method {method}"),
        }
    }

    fn binary(&mut self, expr: &Expr, op: BinOp, l: &Expr, r: &Expr, line: u64) -> String {
        if matches!(op, BinOp::And | BinOp::Or) {
            // Short-circuit: the right operand must stay unevaluated.
            let (lc, rc) = (self.expr(l), self.expr(r));
            return format!("({lc} {} {rc})", op.symbol());
        }
        if op == BinOp::Coalesce {
            // The right side is only evaluated when the left one is `none`.
            let opt_ty = self.info.ty(l).clone();
            let lc = self.expr(l);
            let rc = self.expr(r);
            let t = self.fresh("t_opt");
            // When the right side has the same optional type as the left, the result is that optional.
            let present = if *self.info.final_ty(r) == opt_ty { t.clone() } else { format!("{t}.value") };
            let _ = expr;
            if !has_value(self.info.final_ty(r)) {
                // `opt ?? panic(...)`: a C conditional cannot have a `void` branch.
                return format!("({{ {} {t} = {lc}; if (!{t}.some) {{ {rc}; }} {t}.value; }})", c_type(&opt_ty));
            }
            return format!("({{ {} {t} = {lc}; {t}.some ? {present} : ({rc}); }})", c_type(&opt_ty));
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
            (BinOp::Eq | BinOp::Ne, Ty::Enum(..)) => format!("(({a}).tag {} ({b}).tag)", op.symbol()),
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

    fn call(&mut self, callee: &str, args: &[Arg], line: u64) -> String {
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
            "error" => {
                let c = self.expr(&args[0].expr);
                format!("((lu_error){{{c}}})")
            }
            "chr" => {
                let c = self.expr(&args[0].expr);
                format!("lu_chr({c}, {line})")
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
        let ExprKind::If { then, otherwise, .. } = &expr.kind else { unreachable!() };
        let is_let = self.open_if(expr);
        self.value_block(then, tmp);
        if is_let {
            self.scopes.pop();
        }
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
        if is_let {
            self.indent -= 1;
            self.line("}");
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
        if has_value(self.info.final_ty(e)) {
            let c = self.expr(e);
            self.line(&format!("{tmp} = {c};"));
        } else {
            self.discard(e);
        }
    }

    /// The C statements that hand an error of type `from` to the enclosing
    /// `catch`, or return it from the current function, converting it to the
    /// general `Error` where that is expected.
    fn fail_with(&mut self, err: &str, from: &Ty) -> String {
        let to = match self.try_stack.last() {
            Some((_, _, ty)) => ty.clone(),
            None => match &self.current_ret {
                Ty::Result(_, e) => (**e).clone(),
                _ => unreachable!("`?` outside a fallible function"),
            },
        };
        let err = if *from == to { err.to_string() } else { format!("((lu_error){{{}}})", self.error_message(from, err)) };
        match self.try_stack.last() {
            Some((label, var, _)) => format!("{var} = {err}; goto {label};"),
            None => format!("return (({}){{.ok = false, .err = {err}}});", c_type(&self.current_ret)),
        }
    }

    /// The message of a typed error, from its `message()` method.
    fn error_message(&mut self, ty: &Ty, c: &str) -> String {
        match ty {
            Ty::ErrorT => format!("({c}).message"),
            Ty::Iface(name, _) => {
                let t = self.fresh("t_dyn");
                format!("({{ Lu_{name} {t} = {c}; {t}.vt->m_message({t}.data); }})")
            }
            _ => format!("{}({c})", method_name(ty.type_name().expect("checked error type"), "message")),
        }
    }

    /// `fallible?`
    fn propagate(&mut self, inner: &Expr) -> String {
        let result_ty = self.info.final_ty(inner).clone();
        let Ty::Result(value, err_ty) = &result_ty else { unreachable!() };
        let c = self.expr(inner);
        let t = self.fresh("t_res");
        let fail = self.fail_with(&format!("{t}.err"), err_ty);
        let r = c_type(&result_ty);
        if has_value(value) {
            format!("({{ {r} {t} = {c}; if (!{t}.ok) {{ {fail} }} {t}.value; }})")
        } else {
            format!("({{ {r} {t} = {c}; if (!{t}.ok) {{ {fail} }} }})")
        }
    }

    /// `fallible or ...` as a value.
    fn or_expr(&mut self, expr: &Expr) -> String {
        let ty = self.info.ty(expr).clone();
        let tmp = has_value(&ty).then(|| self.fresh("t_or"));
        self.flatten(|g| {
            if let Some(tmp) = &tmp {
                g.line(&format!("{} {tmp};", c_type(&ty)));
            }
            g.or_lines(expr, tmp.as_deref());
            if let Some(tmp) = &tmp {
                g.line(&format!("{tmp};"));
            }
        })
    }

    fn or_lines(&mut self, expr: &Expr, tmp: Option<&str>) {
        let ExprKind::Or { value, binding, handler } = &expr.kind else { unreachable!() };
        let result_ty = self.info.final_ty(value).clone();
        let Ty::Result(inner, err_ty) = &result_ty else { unreachable!() };
        let c = self.expr(value);
        let t = self.fresh("t_res");
        self.line(&format!("{} {t} = {c};", c_type(&result_ty)));
        self.line(&format!("if ({t}.ok) {{"));
        if let (Some(tmp), true) = (tmp, has_value(inner)) {
            self.line(&format!("    {tmp} = {t}.value;"));
        }
        self.line("} else {");
        self.indent += 1;
        self.scopes.push(HashMap::new());
        match handler {
            OrHandler::Value(fallback) => match tmp {
                Some(tmp) => self.assign_value(fallback, tmp),
                None => self.discard(fallback),
            },
            OrHandler::Block(block) => {
                if let Some((name, _)) = binding {
                    if name != "_" {
                        let c_name = self.declare(name, false);
                        self.line(&format!("{} {c_name} = {t}.err;", c_type(err_ty)));
                    }
                }
                if tmp.is_some() {
                    self.value_block(block, tmp);
                } else {
                    self.indent -= 1;
                    self.block(block);
                    self.indent += 1;
                }
            }
        }
        self.scopes.pop();
        self.indent -= 1;
        self.line("}");
    }

    /// `try { ... } catch err { ... }` as a value.
    fn try_expr(&mut self, expr: &Expr) -> String {
        let ty = self.info.ty(expr).clone();
        let tmp = has_value(&ty).then(|| self.fresh("t_try"));
        self.flatten(|g| {
            if let Some(tmp) = &tmp {
                g.line(&format!("{} {tmp};", c_type(&ty)));
            }
            g.try_lines(expr, tmp.as_deref());
            if let Some(tmp) = &tmp {
                g.line(&format!("{tmp};"));
            }
        })
    }

    /// The body runs with a `catch` label on the stack, so `?` inside it jumps
    /// there with the error in `err`.
    fn try_lines(&mut self, expr: &Expr, tmp: Option<&str>) {
        let ExprKind::TryCatch { body, binding, handler } = &expr.kind else { unreachable!() };
        let label = self.fresh("lu_catch");
        let end = self.fresh("lu_end");
        let err = self.fresh("t_err");
        let err_ty = self.info.catch_types[&expr.id].clone();
        self.line(&format!("{} {err};", c_type(&err_ty)));
        self.line("{");
        self.try_stack.push((label.clone(), err.clone(), err_ty.clone()));
        if tmp.is_some() {
            self.indent += 1;
            self.value_block(body, tmp);
            self.indent -= 1;
        } else {
            self.block(body);
        }
        self.try_stack.pop();
        self.line("}");
        self.line(&format!("goto {end};"));
        self.line(&format!("{label}: ;"));
        self.line("{");
        self.indent += 1;
        self.scopes.push(HashMap::new());
        let (name, _) = binding;
        if name != "_" {
            let c_name = self.declare(name, false);
            self.line(&format!("{} {c_name} = {err};", c_type(&err_ty)));
        }
        if tmp.is_some() {
            self.value_block(handler, tmp);
        } else {
            self.indent -= 1;
            self.block(handler);
            self.indent += 1;
        }
        self.scopes.pop();
        self.indent -= 1;
        self.line("}");
        self.line(&format!("{end}: ;"));
    }

    /// Calls into `std/fs`, `std/os` and `std/io`; `cs` are the arguments.
    fn module_call(&mut self, module: &str, name: &str, cs: &[String]) -> String {
        let opt_str = c_type(&Ty::Optional(Box::new(Ty::Str)));
        let str_list = Ty::List(Box::new(Ty::Str));
        let (out, err, ok) = (self.fresh("t_out"), self.fresh("t_err"), self.fresh("t_ok"));
        match (module, name) {
            ("http", "get" | "post") => {
                let r = c_type(&Ty::fallible(Ty::Str));
                let (method, body, has_body) = if name == "post" { ("POST", cs[2].clone(), "true") } else { ("GET", "(lu_str){0}".to_string(), "false") };
                let h = self.fresh("t_headers");
                format!(
                    "({{ {} {h} = {}; lu_str {out} = {{0}}; lu_error {err} = {{0}}; bool {ok} = lu_http(\"{method}\", {}, {h}.ptr, {h}.len, {body}, {has_body}, &{out}, &{err}); ({r}){{{ok}, {out}, {err}}}; }})",
                    c_type(&str_list),
                    cs[1],
                    cs[0]
                )
            }
            ("time", "sleep") => format!("lu_sleep_ms({})", cs[0]),
            ("time", "now_ms") => "lu_now_ms()".to_string(),
            ("sys", "listen" | "connect" | "accept") => {
                let r = c_type(&Ty::fallible(Ty::Int));
                let call = match name {
                    "listen" => format!("lu_sock_open({}, true, &{out}, &{err})", cs[0]),
                    "connect" => format!("lu_sock_open({}, false, &{out}, &{err})", cs[0]),
                    _ => format!("lu_sock_accept({}, &{out}, &{err})", cs[0]),
                };
                format!("({{ int64_t {out} = 0; lu_error {err} = {{0}}; bool {ok} = {call}; ({r}){{{ok}, {out}, {err}}}; }})")
            }
            ("sys", "write" | "ws_send") => {
                let r = c_type(&Ty::fallible(Ty::Unit));
                let call = if name == "write" { format!("lu_sock_write({}, {}, &{err})", cs[0], cs[1]) } else { format!("lu_ws_send({}, {}, {}, &{err})", cs[0], cs[1], cs[2]) };
                format!("({{ lu_error {err} = {{0}}; bool {ok} = {call}; ({r}){{{ok}, {err}}}; }})")
            }
            ("sys", "read_until" | "read_n") => {
                let r = c_type(&Ty::fallible(Ty::Str));
                let call = if name == "read_until" { format!("lu_sock_read_until({}, {}, {}, &{out}, &{err})", cs[0], cs[1], cs[2]) } else { format!("lu_sock_read_n({}, {}, &{out}, &{err})", cs[0], cs[1]) };
                format!("({{ lu_str {out} = {{0}}; lu_error {err} = {{0}}; bool {ok} = {call}; ({r}){{{ok}, {out}, {err}}}; }})")
            }
            ("sys", "ws_recv") => {
                let r = c_type(&Ty::fallible(Ty::Optional(Box::new(Ty::Str))));
                let some = self.fresh("t_some");
                format!(
                    "({{ lu_str {out} = {{0}}; lu_error {err} = {{0}}; bool {some} = false; bool {ok} = lu_ws_recv({}, {}, &{some}, &{out}, &{err}); ({r}){{.ok = {ok}, .value = ({opt_str}){{{some}, {out}}}, .err = {err}}}; }})",
                    cs[0], cs[1]
                )
            }
            ("sys", "close") => format!("lu_sock_close({})", cs[0]),
            ("sys", "shutdown") => format!("lu_sock_shutdown({})", cs[0]),
            ("sys", "timeout") => format!("lu_sock_timeout({}, {})", cs[0], cs[1]),
            ("sys", "lower") => format!("lu_lower_ascii({})", cs[0]),
            ("sys", "utf8_valid") => format!("({{ lu_str t_s = {}; lu_utf8_valid(t_s.ptr, t_s.len); }})", cs[0]),
            ("sys", "ws_close") => format!("lu_ws_close({}, {})", cs[0], cs[1]),
            ("sys", "percent_decode") => format!("lu_percent_decode({})", cs[0]),
            ("sys", "ws_accept_key") => format!("lu_ws_accept_key({})", cs[0]),
            ("sys", "ws_new_key") => "lu_ws_new_key()".to_string(),
            ("sys", "script") => "lu_script".to_string(),
            ("fs", "read_file") => {
                let r = c_type(&Ty::fallible(Ty::Str));
                format!(
                    "({{ lu_str {out} = {{0}}; lu_error {err} = {{0}}; bool {ok} = lu_fs_read_file({}, &{out}, &{err}); ({r}){{{ok}, {out}, {err}}}; }})",
                    cs[0]
                )
            }
            ("fs", "write_file") => {
                let r = c_type(&Ty::fallible(Ty::Unit));
                format!(
                    "({{ lu_error {err} = {{0}}; bool {ok} = lu_fs_write_file({}, {}, &{err}); ({r}){{{ok}, {err}}}; }})",
                    cs[0], cs[1]
                )
            }
            ("fs", "exists") => format!("lu_fs_exists({})", cs[0]),
            ("fs", "list_dir") => {
                let l = c_type(&str_list);
                let r = c_type(&Ty::fallible(str_list.clone()));
                let n = self.fresh("t_count");
                format!(
                    "({{ lu_str *{out} = 0; int64_t {n} = 0; lu_error {err} = {{0}}; bool {ok} = lu_fs_list_dir({}, &{out}, &{n}, &{err}); ({r}){{{ok}, {ok} ? {l}_from({n}, {out}) : ({l}){{0}}, {err}}}; }})",
                    cs[0]
                )
            }
            ("os", "args") => "lu_os_args()".to_string(),
            ("os", "env") => {
                format!("({{ lu_str {out} = {{0}}; bool {ok} = lu_os_env({}, &{out}); ({opt_str}){{{ok}, {out}}}; }})", cs[0])
            }
            ("os", "exit") => format!("lu_os_exit({})", cs[0]),
            ("os", "run") => {
                let r = c_type(&Ty::fallible(Ty::Int));
                let l = c_type(&str_list);
                let a = self.fresh("t_args");
                let code = self.fresh("t_code");
                format!(
                    "({{ {l} {a} = {}; int64_t {code} = 0; lu_error {err} = {{0}}; bool {ok} = lu_os_run({}, {a}.ptr, {a}.len, &{code}, &{err}); ({r}){{{ok}, {code}, {err}}}; }})",
                    cs[1], cs[0]
                )
            }
            ("io", "read_line") => {
                format!("({{ lu_str {out} = {{0}}; bool {ok} = lu_io_read_line(&{out}); ({opt_str}){{{ok}, {out}}}; }})")
            }
            ("io", "write") => format!("lu_io_write({})", cs[0]),
            ("io", "eprint") => format!("lu_io_eprint({})", cs[0]),
            _ => unreachable!("unknown std function {module}.{name}"),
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

    #[test]
    fn type_keys_are_unique_and_readable() {
        assert_eq!(type_key(&Ty::List(Box::new(Ty::Optional(Box::new(Ty::Str))))), "LOs");
        assert_eq!(type_key(&Ty::Struct("A_b".into(), Vec::new())), "T3A_b");
    }
}
