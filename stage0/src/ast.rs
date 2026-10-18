//! Abstract syntax tree for Lu0.

use crate::diag::Span;

/// Unique id of an expression, used to attach type information.
pub type NodeId = u32;

#[derive(Debug, Clone)]
pub struct Program {
    pub items: Vec<Item>,
    /// The offset where the standard library written in Lu starts (`usize::MAX`
    /// without it): its declarations may use names containing `__`.
    pub std_from: usize,
    /// The standard modules written in Lu, by the offset where each starts.
    pub std_files: Vec<(usize, String)>,
}

#[derive(Debug, Clone)]
pub enum Item {
    Fn(FnDecl),
    Struct(StructDecl),
    Enum(EnumDecl),
    Interface(InterfaceDecl),
    Const(ConstDecl),
    /// `import "std/fs"`
    Import { path: String, span: Span },
}

/// One capability of a `uses` clause: `net("*.wikipedia.org")`,
/// `fs.read("./data")`, `exit`...
#[derive(Debug, Clone)]
pub struct Capability {
    /// `net`, `fs.read`, `fs.write`, `env` or `exit`.
    pub kind: String,
    pub arg: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct FnDecl {
    pub name: String,
    pub name_span: Span,
    /// The `///` comment before it.
    pub doc: Option<String>,
    /// The `uses` clause: what the function may touch (`None` without one).
    pub uses: Option<Vec<Capability>>,
    pub type_params: Vec<TypeParam>,
    /// `Some` for methods: `fn (u: User) greet()`.
    pub receiver: Option<Param>,
    pub params: Vec<Param>,
    pub ret: Option<TypeExpr>,
    pub body: Block,
}

/// A type parameter: `T`, `T: Ordered` or `T: Shape + Eq`.
#[derive(Debug, Clone)]
pub struct TypeParam {
    pub name: String,
    pub bounds: Vec<TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Read-only borrow (the default).
    Read,
    /// Exclusive mutable borrow: `p: mut T`.
    Mut,
    /// Ownership transfer: `p: own T`.
    Own,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub doc: Option<String>,
    pub mode: Mode,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct StructDecl {
    pub name: String,
    pub name_span: Span,
    pub doc: Option<String>,
    pub type_params: Vec<TypeParam>,
    pub is_copy: bool,
    pub fields: Vec<FieldDecl>,
}

#[derive(Debug, Clone)]
pub struct FieldDecl {
    pub name: String,
    pub doc: Option<String>,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumDecl {
    pub name: String,
    pub name_span: Span,
    pub type_params: Vec<TypeParam>,
    pub variants: Vec<VariantDecl>,
}

#[derive(Debug, Clone)]
pub struct VariantDecl {
    pub name: String,
    pub span: Span,
    pub fields: Vec<FieldDecl>,
}

#[derive(Debug, Clone)]
pub struct InterfaceDecl {
    pub name: String,
    pub name_span: Span,
    pub type_params: Vec<TypeParam>,
    pub methods: Vec<InterfaceMethod>,
}

/// `fn area() -> int` or `fn mut scale(by: int)` inside an interface.
#[derive(Debug, Clone)]
pub struct InterfaceMethod {
    pub name: String,
    pub span: Span,
    /// The receiver mode: `Read`, or `Mut` for `fn mut`.
    pub mode: Mode,
    pub params: Vec<Param>,
    pub ret: Option<TypeExpr>,
}

#[derive(Debug, Clone)]
pub struct ConstDecl {
    pub name: String,
    pub name_span: Span,
    pub ty: Option<TypeExpr>,
    pub value: Expr,
}

#[derive(Debug, Clone)]
pub struct TypeExpr {
    pub kind: TypeKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum TypeKind {
    /// `int`, `str`, `User`...
    Named(String),
    /// A generic type with arguments: `Stack[int]`.
    App(String, Vec<TypeExpr>),
    /// `[]T`
    List(Box<TypeExpr>),
    /// `?T`
    Optional(Box<TypeExpr>),
    /// `map[K]V`
    Map(Box<TypeExpr>, Box<TypeExpr>),
    /// `T!E`: the value type (`None` for `!E` alone, "nothing, may fail")
    /// and the error type (`None` for the general `Error`).
    Result(Option<Box<TypeExpr>>, Option<Box<TypeExpr>>),
    /// `fn(A, mut B) -> R`; no result type means nothing is returned.
    Fn(Vec<(Mode, TypeExpr)>, Option<Box<TypeExpr>>),
}

#[derive(Debug, Clone)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Set,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Let {
        name: String,
        name_span: Span,
        mutable: bool,
        ty: Option<TypeExpr>,
        value: Expr,
    },
    Assign {
        target: Expr,
        op: AssignOp,
        value: Expr,
    },
    Expr(Expr),
    Return(Option<Expr>, Span),
    Break(Span),
    Continue(Span),
    For(ForStmt),
}

#[derive(Debug, Clone)]
pub struct ForStmt {
    pub kind: ForKind,
    pub body: Block,
}

#[derive(Debug, Clone)]
pub enum ForKind {
    /// `for { }`
    Infinite,
    /// `for cond { }`
    Cond(Expr),
    /// `for i in start..end { }`
    Range {
        var: String,
        var_span: Span,
        start: Expr,
        end: Expr,
    },
    /// `for x in list { }` or `for x in own list { }`
    Each {
        var: String,
        var_span: Span,
        owned: bool,
        iter: Expr,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    /// `a ?? b`
    Coalesce,
}

impl BinOp {
    pub fn symbol(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "&&",
            BinOp::Or => "||",
            BinOp::Coalesce => "??",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub id: NodeId,
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum StrSegment {
    Text(String),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub struct Arg {
    /// The argument was written as `mut x`.
    pub mut_mark: bool,
    pub expr: Expr,
}

#[derive(Debug, Clone)]
pub struct FieldInit {
    pub name: String,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    Int(i64),
    Bool(bool),
    Str(Vec<StrSegment>),
    /// `none`
    None,
    /// `[a, b, c]`
    List(Vec<Expr>),
    /// `{key: value, ...}`
    Map(Vec<(Expr, Expr)>),
    /// `fallible?`: the value, or propagate the error
    Propagate(Box<Expr>),
    /// `fallible or fallback` and `fallible or err { ... }`
    Or {
        value: Box<Expr>,
        binding: Option<(String, Span)>,
        handler: OrHandler,
    },
    /// `try { ... } catch err { ... }`
    TryCatch {
        body: Block,
        binding: (String, Span),
        handler: Block,
    },
    Ident(String),
    /// `list[index]`
    Index(Box<Expr>, Box<Expr>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Call {
        callee: String,
        callee_span: Span,
        /// Explicit type arguments: `max[int](a, b)`.
        type_args: Vec<TypeExpr>,
        args: Vec<Arg>,
    },
    Field(Box<Expr>, String, Span),
    /// `receiver.method(args)`; also `Enum.Variant(args)`, told apart by the checker.
    MethodCall {
        receiver: Box<Expr>,
        method: String,
        method_span: Span,
        args: Vec<Arg>,
    },
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<Arm>,
    },
    StructLit {
        name: String,
        /// Explicit type arguments: `Stack[int]{}`.
        type_args: Vec<TypeExpr>,
        fields: Vec<FieldInit>,
    },
    /// A generic type used as the base of a variant: `Tree[int]` in `Tree[int].Leaf`.
    TypePath(String, Vec<TypeExpr>),
    If {
        /// `if let name = cond`: `cond` is optional and `name` holds its value in `then`.
        binding: Option<(String, Span)>,
        cond: Box<Expr>,
        then: Block,
        otherwise: Option<Box<Else>>,
    },
    /// `fn(x: int, y) -> int { ... }`
    Closure(Box<Closure>),
    /// `spawn { ... }`, and `spawn f(x)` as `spawn { return f(x) }`: the body
    /// of the task, with no parameters.
    Spawn(Box<Closure>),
    /// `chan[T]()` or `chan[T](capacity)`
    ChanNew { item: TypeExpr, cap: Option<Box<Expr>> },
    /// `ch <- value`, a statement.
    Send { chan: Box<Expr>, value: Box<Expr> },
    /// `<-ch`: `?T`, `none` once the channel is closed and empty.
    Recv(Box<Expr>),
    /// `select { ... }`, a statement.
    Select(Vec<SelectArm>),
    /// `scope { ... }`: waits for the tasks spawned in it.
    Scope(Block),
}

#[derive(Debug, Clone)]
pub struct SelectArm {
    pub kind: SelectKind,
    pub body: ArmBody,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum SelectKind {
    /// `msg = <-ch` or `<-ch`
    Recv { binding: Option<(String, Span)>, chan: Expr },
    /// `ch <- value`
    Send { chan: Expr, value: Expr },
    /// `after(ms)`
    After(Expr),
}

#[derive(Debug, Clone)]
pub struct Closure {
    pub params: Vec<ClosureParam>,
    /// Whether the closure escapes, decided when checking the generic
    /// program and kept by its expansion (`None` until then).
    pub escapes: Option<bool>,
    /// `None` when not written: taken from the context, or nothing.
    pub ret: Option<TypeExpr>,
    pub body: Block,
}

/// A closure parameter; its type (and mode) may come from the context.
#[derive(Debug, Clone)]
pub struct ClosureParam {
    pub name: String,
    pub mode: Mode,
    pub ty: Option<TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum Else {
    Block(Block),
    If(Expr),
}

#[derive(Debug, Clone)]
pub struct Arm {
    pub pattern: Pattern,
    pub body: ArmBody,
}

#[derive(Debug, Clone)]
pub enum ArmBody {
    Expr(Expr),
    Block(Block),
}

#[derive(Debug, Clone)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum PatternKind {
    Wildcard,
    Int(i64),
    Str(String),
    Bool(bool),
    /// `Name` or `Name(a, _, c)`. `bindings` is `None` without parentheses.
    Variant {
        name: String,
        bindings: Option<Vec<(String, Span)>>,
    },
}

#[derive(Debug, Clone)]
pub enum OrHandler {
    /// `or 0`
    Value(Box<Expr>),
    /// `or err { ... }`
    Block(Block),
}
