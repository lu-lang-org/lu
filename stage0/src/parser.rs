//! Recursive-descent parser for Lu0. Stops at the first syntax error.

use crate::ast::*;
use crate::diag::{Diag, Span};
use crate::lexer::{self, StrPart, Tok, Token};

#[cfg(test)]
pub fn parse(src: &str) -> Result<Program, Diag> {
    parse_module(&crate::source::SourceMap::single("test.lu", src))
}

/// Parses every file of a module into one program. Each file is parsed on
/// its own, so a declaration cannot start in one file and end in another.
pub fn parse_module(map: &crate::source::SourceMap) -> Result<Program, Diag> {
    let mut items = Vec::new();
    let mut next_id = 0;
    for file in &map.files {
        let tokens = lexer::lex_at(&file.src, file.base)?;
        let docs = doc_comments(&file.src, file.base, &tokens);
        let mut parser = Parser { tokens, pos: 0, type_args_start: 0, next_id, no_struct_lit: false, docs };
        items.extend(parser.program()?.items);
        next_id = parser.next_id;
    }
    let std_from = map.files.iter().find(|f| f.path.starts_with("<std>")).map_or(usize::MAX, |f| f.base);
    let std_files = map
        .files
        .iter()
        .filter_map(|f| Some((f.base, format!("std/{}", f.path.strip_prefix("<std>/")?.strip_suffix(".lu")?))))
        .collect();
    Ok(Program { items, std_from, std_files })
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    /// Where the last speculative type argument list started.
    type_args_start: usize,
    next_id: NodeId,
    /// Set while parsing `if`/`for` headers, where `Name {` opens the body.
    no_struct_lit: bool,
    /// `///` comments, by the offset of the token they document.
    docs: std::collections::HashMap<usize, String>,
}

/// The `///` comment lines right before each token (no other line between),
/// by the token's offset, without the slashes.
fn doc_comments(src: &str, base: usize, tokens: &[Token]) -> std::collections::HashMap<usize, String> {
    let mut docs = std::collections::HashMap::new();
    let mut prev_end = 0;
    for token in tokens {
        let start = token.span.start - base;
        if start < prev_end {
            continue;
        }
        let gap = &src[prev_end..start];
        let mut lines: Vec<&str> = gap.split('\n').collect();
        lines.pop(); // the text before the token on its own line
        let mut doc: Vec<&str> = Vec::new();
        for line in lines.iter().rev() {
            let line = line.trim();
            // `////` is an ordinary comment, and so are `//` lines in between.
            match line.strip_prefix("///") {
                Some(text) if !text.starts_with('/') => doc.push(text.strip_prefix(' ').unwrap_or(text).trim_end()),
                _ if line.starts_with("//") => {}
                _ => break,
            }
        }
        if !doc.is_empty() {
            doc.reverse();
            docs.insert(token.span.start, doc.join("\n").trim().to_string());
        }
        prev_end = token.span.end - base;
    }
    docs
}

type PResult<T> = Result<T, Diag>;

fn unsupported(what: &str, span: Span) -> Diag {
    Diag::new(format!("{what} is not supported in Lu0 yet"), span)
        .with_help("see the Lu0 slice table in SPEC.md §17")
}

impl Parser {
    // ---------------------------------------------------------------- helpers

    fn peek(&self) -> &Tok {
        &self.tokens[self.pos].tok
    }

    fn peek_at(&self, offset: usize) -> &Tok {
        let i = (self.pos + offset).min(self.tokens.len() - 1);
        &self.tokens[i].tok
    }

    fn span(&self) -> Span {
        self.tokens[self.pos].span
    }

    fn bump(&mut self) -> Token {
        let token = self.tokens[self.pos].clone();
        if self.pos < self.tokens.len() - 1 {
            self.pos += 1;
        }
        token
    }

    fn at(&self, tok: &Tok) -> bool {
        self.peek() == tok
    }

    fn eat(&mut self, tok: &Tok) -> bool {
        if self.at(tok) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, tok: &Tok, context: &str) -> PResult<Span> {
        if self.at(tok) {
            Ok(self.bump().span)
        } else {
            Err(self.error_expected(&format!("`{}` {context}", describe_plain(tok))))
        }
    }

    fn error_expected(&self, what: &str) -> Diag {
        Diag::new(format!("expected {what}, found {}", self.peek().describe()), self.span())
    }

    fn ident(&mut self, what: &str) -> PResult<(String, Span)> {
        match self.peek().clone() {
            Tok::Ident(name) => {
                let span = self.bump().span;
                Ok((name, span))
            }
            _ => Err(self.error_expected(what)),
        }
    }

    fn skip_semis(&mut self) {
        while self.eat(&Tok::Semi) {}
    }

    fn new_expr(&mut self, kind: ExprKind, span: Span) -> Expr {
        let id = self.next_id;
        self.next_id += 1;
        Expr { id, kind, span }
    }

    // ------------------------------------------------------------------ items

    fn program(&mut self) -> PResult<Program> {
        let mut items = Vec::new();
        loop {
            self.skip_semis();
            if self.at(&Tok::Eof) {
                break;
            }
            items.push(self.item()?);
        }
        Ok(Program { items, std_from: usize::MAX, std_files: Vec::new() })
    }

    /// The doc comment of the current token.
    fn doc(&self) -> Option<String> {
        self.docs.get(&self.span().start).cloned()
    }

    fn item(&mut self) -> PResult<Item> {
        let doc = self.doc();
        // Lu0 compiles a single module, so `pub` is accepted and ignored.
        self.eat(&Tok::Pub);
        let doc = doc.or_else(|| self.doc());
        match self.peek() {
            Tok::Fn => {
                let mut f = self.fn_decl()?;
                f.doc = doc;
                Ok(Item::Fn(f))
            }
            Tok::Struct | Tok::Copy => {
                let mut s = self.struct_decl()?;
                s.doc = doc;
                Ok(Item::Struct(s))
            }
            Tok::Const => Ok(Item::Const(self.const_decl()?)),
            Tok::Enum => Ok(Item::Enum(self.enum_decl()?)),
            Tok::Interface => Ok(Item::Interface(self.interface_decl()?)),
            Tok::Import => {
                let start = self.bump().span;
                match self.peek().clone() {
                    Tok::Str(parts) => match parts.as_slice() {
                        [StrPart::Text(path)] => {
                            let end = self.bump().span;
                            self.end_of_statement()?;
                            Ok(Item::Import { path: path.clone(), span: start.to(end) })
                        }
                        _ => Err(Diag::new("an import path cannot use interpolation", self.span())),
                    },
                    _ => Err(self.error_expected("a module path such as `\"std/fs\"`")),
                }
            }
            Tok::Type => Err(unsupported("`type` aliases", self.span())),
            Tok::Test => Err(unsupported("`test fn`", self.span())),
            _ => Err(self.error_expected("`fn`, `struct`, `enum`, `interface` or `const`")),
        }
    }

    /// `uses net("host"), fs.read("dir"), exit`: what a function may touch.
    fn uses_clause(&mut self) -> PResult<Option<Vec<Capability>>> {
        if !self.eat(&Tok::Uses) {
            return Ok(None);
        }
        let mut caps = Vec::new();
        loop {
            let (mut kind, mut span) = self.ident("a capability, such as `net(\"host\")`")?;
            if self.eat(&Tok::Dot) {
                let (sub, sub_span) = self.ident("a capability, such as `fs.read(\"dir\")`")?;
                kind = format!("{kind}.{sub}");
                span = span.to(sub_span);
            }
            let arg = if self.eat(&Tok::LParen) {
                let arg = match self.peek().clone() {
                    Tok::Str(parts) => match parts.as_slice() {
                        [StrPart::Text(text)] => text.clone(),
                        [] => String::new(),
                        _ => return Err(Diag::new("a capability takes a plain string, without interpolation", self.span())),
                    },
                    _ => return Err(self.error_expected("a string, such as `\"*.example.org\"`")),
                };
                self.bump();
                span = span.to(self.expect(&Tok::RParen, "to close the capability")?);
                Some(arg)
            } else {
                None
            };
            caps.push(Capability { kind, arg, span });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        Ok(Some(caps))
    }

    fn fn_decl(&mut self) -> PResult<FnDecl> {
        self.expect(&Tok::Fn, "to start a function")?;
        let receiver = if self.eat(&Tok::LParen) {
            let receiver = self.param()?;
            self.expect(&Tok::RParen, "to close the receiver")?;
            Some(receiver)
        } else {
            None
        };
        let what = if receiver.is_some() { "method name" } else { "function name" };
        let (name, name_span) = self.ident(what)?;
        let type_params = self.type_params()?;
        self.expect(&Tok::LParen, "after the function name")?;
        let mut params = Vec::new();
        while !self.at(&Tok::RParen) {
            params.push(self.param()?);
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.expect(&Tok::RParen, "to close the parameter list")?;
        let ret = self.ret_type()?;
        let uses = self.uses_clause()?;
        let body = self.block()?;
        Ok(FnDecl { name, name_span, doc: None, uses, type_params, receiver, params, ret, body })
    }

    /// An optional `-> T`, where `-> !` means "nothing, may fail" and
    /// `-> !E` "nothing, may fail with an `E`".
    fn ret_type(&mut self) -> PResult<Option<TypeExpr>> {
        if !self.eat(&Tok::Arrow) {
            return Ok(None);
        }
        if self.at(&Tok::Bang) {
            let mut span = self.bump().span;
            let err = self.error_type()?;
            if let Some(e) = &err {
                span = span.to(e.span);
            }
            return Ok(Some(TypeExpr { kind: TypeKind::Result(None, err), span }));
        }
        Ok(Some(self.type_expr()?))
    }

    /// The `E` right after the `!` of `T!E`, if any.
    fn error_type(&mut self) -> PResult<Option<Box<TypeExpr>>> {
        if matches!(self.peek(), Tok::Ident(_)) {
            return Ok(Some(Box::new(self.base_type()?)));
        }
        Ok(None)
    }

    fn mode(&mut self) -> Mode {
        if self.eat(&Tok::Mut) {
            Mode::Mut
        } else if self.eat(&Tok::Own) {
            Mode::Own
        } else {
            Mode::Read
        }
    }

    /// `fn(x: int, y) -> int { ... }`
    fn closure(&mut self) -> PResult<Expr> {
        let start = self.expect(&Tok::Fn, "")?;
        self.expect(&Tok::LParen, "after `fn` in a closure")?;
        let mut params = Vec::new();
        while !self.at(&Tok::RParen) {
            let (name, span) = self.ident("parameter name")?;
            let (mode, ty) = if self.eat(&Tok::Colon) {
                let mode = self.mode();
                (mode, Some(self.type_expr()?))
            } else {
                (Mode::Read, None)
            };
            let span = ty.as_ref().map_or(span, |t| span.to(t.span));
            params.push(ClosureParam { name, mode, ty, span });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.expect(&Tok::RParen, "to close the parameter list")?;
        let ret = self.ret_type()?;
        let body = self.block()?;
        let span = start.to(body.span);
        Ok(self.new_expr(ExprKind::Closure(Box::new(Closure { params, escapes: None, ret, body })), span))
    }

    fn param(&mut self) -> PResult<Param> {
        let doc = self.doc();
        let (name, start) = self.ident("parameter name")?;
        self.expect(&Tok::Colon, "after the parameter name")?;
        let mode = self.mode();
        let ty = self.type_expr()?;
        let span = start.to(ty.span);
        Ok(Param { name, doc, mode, ty, span })
    }

    fn struct_decl(&mut self) -> PResult<StructDecl> {
        let is_copy = self.eat(&Tok::Copy);
        self.expect(&Tok::Struct, "after `copy`")?;
        let (name, name_span) = self.ident("struct name")?;
        let type_params = self.type_params()?;
        self.expect(&Tok::LBrace, "to open the struct body")?;
        let mut fields = Vec::new();
        loop {
            while self.eat(&Tok::Semi) || self.eat(&Tok::Comma) {}
            if self.at(&Tok::RBrace) {
                break;
            }
            let doc = self.doc();
            self.eat(&Tok::Pub);
            let doc = doc.or_else(|| self.doc());
            let (field, start) = self.ident("field name")?;
            self.expect(&Tok::Colon, "after the field name")?;
            let ty = self.type_expr()?;
            let span = start.to(ty.span);
            fields.push(FieldDecl { name: field, doc, ty, span });
            if !matches!(self.peek(), Tok::Semi | Tok::Comma | Tok::RBrace) {
                return Err(self.error_expected("`,` or a new line after the field"));
            }
        }
        self.expect(&Tok::RBrace, "to close the struct body")?;
        Ok(StructDecl { name, name_span, doc: None, type_params, is_copy, fields })
    }

    fn enum_decl(&mut self) -> PResult<EnumDecl> {
        self.expect(&Tok::Enum, "")?;
        let (name, name_span) = self.ident("enum name")?;
        let type_params = self.type_params()?;
        self.expect(&Tok::LBrace, "to open the enum body")?;
        let mut variants = Vec::new();
        loop {
            while self.eat(&Tok::Semi) || self.eat(&Tok::Comma) {}
            if self.at(&Tok::RBrace) {
                break;
            }
            let (variant, start) = self.ident("variant name")?;
            let mut fields = Vec::new();
            let mut span = start;
            if self.eat(&Tok::LParen) {
                while !self.at(&Tok::RParen) {
                    let (field, field_start) = self.ident("variant field name")?;
                    if !self.at(&Tok::Colon) {
                        return Err(self.error_expected("`:` after the variant field name")
                            .with_help("variant fields are named: `Circle(radius: int)`"));
                    }
                    self.bump();
                    let ty = self.type_expr()?;
                    fields.push(FieldDecl { name: field, doc: None, span: field_start.to(ty.span), ty });
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                span = start.to(self.expect(&Tok::RParen, "to close the variant fields")?);
            }
            variants.push(VariantDecl { name: variant, span, fields });
            if !matches!(self.peek(), Tok::Semi | Tok::Comma | Tok::RBrace) {
                return Err(self.error_expected("`,` or a new line after the variant"));
            }
        }
        self.expect(&Tok::RBrace, "to close the enum body")?;
        Ok(EnumDecl { name, name_span, type_params, variants })
    }

    fn interface_decl(&mut self) -> PResult<InterfaceDecl> {
        self.expect(&Tok::Interface, "")?;
        let (name, name_span) = self.ident("interface name")?;
        let type_params = self.type_params()?;
        self.expect(&Tok::LBrace, "to open the interface body")?;
        let mut methods = Vec::new();
        loop {
            self.skip_semis();
            if self.at(&Tok::RBrace) {
                break;
            }
            let start = self.expect(&Tok::Fn, "to declare an interface method")?;
            let mode = if self.eat(&Tok::Mut) {
                Mode::Mut
            } else if self.at(&Tok::Own) {
                return Err(unsupported("`own` receivers in interfaces", self.span()));
            } else {
                Mode::Read
            };
            let (method, method_span) = self.ident("method name")?;
            self.expect(&Tok::LParen, "after the method name")?;
            let mut params = Vec::new();
            while !self.at(&Tok::RParen) {
                params.push(self.param()?);
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
            self.expect(&Tok::RParen, "to close the parameter list")?;
            let ret = self.ret_type()?;
            methods.push(InterfaceMethod { name: method, span: start.to(method_span), mode, params, ret });
            if !matches!(self.peek(), Tok::Semi | Tok::RBrace) {
                return Err(self.error_expected("a new line after the interface method"));
            }
        }
        self.expect(&Tok::RBrace, "to close the interface body")?;
        Ok(InterfaceDecl { name, name_span, type_params, methods })
    }

    fn const_decl(&mut self) -> PResult<ConstDecl> {
        self.expect(&Tok::Const, "")?;
        let (name, name_span) = self.ident("constant name")?;
        let ty = if self.eat(&Tok::Colon) { Some(self.type_expr()?) } else { None };
        self.expect(&Tok::Assign, "after the constant name")?;
        let value = self.expr()?;
        self.end_of_statement()?;
        Ok(ConstDecl { name, name_span, ty, value })
    }

    /// A type, optionally fallible: `T!` applies to the whole type (`[]str!`
    /// is a fallible list).
    fn type_expr(&mut self) -> PResult<TypeExpr> {
        let base = self.base_type()?;
        if self.at(&Tok::Bang) {
            let mut end = self.bump().span;
            let err = self.error_type()?;
            if let Some(e) = &err {
                end = e.span;
            }
            let span = base.span.to(end);
            return Ok(TypeExpr { kind: TypeKind::Result(Some(Box::new(base)), err), span });
        }
        Ok(base)
    }

    fn base_type(&mut self) -> PResult<TypeExpr> {
        match self.peek() {
            Tok::Ident(name) if name == "map" && self.peek_at(1) == &Tok::LBracket => {
                let start = self.bump().span;
                self.bump(); // [
                let key = self.base_type()?;
                self.expect(&Tok::RBracket, "after the map key type")?;
                let value = self.base_type()?;
                let span = start.to(value.span);
                Ok(TypeExpr { kind: TypeKind::Map(Box::new(key), Box::new(value)), span })
            }
            Tok::Ident(_) => {
                let (name, span) = self.ident("a type")?;
                if self.at(&Tok::LBracket) {
                    let (args, end) = self.type_args()?;
                    return Ok(TypeExpr { kind: TypeKind::App(name, args), span: span.to(end) });
                }
                Ok(TypeExpr { kind: TypeKind::Named(name), span })
            }
            Tok::LBracket => {
                let start = self.bump().span;
                if !self.at(&Tok::RBracket) {
                    return Err(unsupported("fixed-size arrays", self.span())
                        .with_help("use a list: `[]T`"));
                }
                self.bump();
                let inner = self.base_type()?;
                let span = start.to(inner.span);
                Ok(TypeExpr { kind: TypeKind::List(Box::new(inner)), span })
            }
            Tok::Question => {
                let start = self.bump().span;
                let inner = self.base_type()?;
                let span = start.to(inner.span);
                Ok(TypeExpr { kind: TypeKind::Optional(Box::new(inner)), span })
            }
            Tok::QuestionQuestion => Err(Diag::new("nested optional types are not supported", self.span())
                .with_help("use a single `?T`")),
            Tok::LParen => Err(unsupported("tuple types", self.span())),
            Tok::Fn => {
                let start = self.bump().span;
                self.expect(&Tok::LParen, "after `fn` in a function type")?;
                let mut params = Vec::new();
                while !self.at(&Tok::RParen) {
                    let mode = self.mode();
                    params.push((mode, self.type_expr()?));
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                let mut end = self.expect(&Tok::RParen, "to close the parameter types")?;
                let ret = self.ret_type()?;
                if let Some(r) = &ret {
                    end = r.span;
                }
                Ok(TypeExpr { kind: TypeKind::Fn(params, ret.map(Box::new)), span: start.to(end) })
            }
            Tok::Chan => {
                let start = self.bump().span;
                let (args, end) = self.type_args()?;
                Ok(TypeExpr { kind: TypeKind::App("chan".to_string(), args), span: start.to(end) })
            }
            _ => Err(self.error_expected("a type")),
        }
    }

    // ------------------------------------------------------------- statements

    fn block(&mut self) -> PResult<Block> {
        let start = self.expect(&Tok::LBrace, "to open a block")?;
        let saved = std::mem::replace(&mut self.no_struct_lit, false);
        let mut stmts = Vec::new();
        loop {
            self.skip_semis();
            if self.at(&Tok::RBrace) || self.at(&Tok::Eof) {
                break;
            }
            stmts.push(self.stmt()?);
        }
        let end = self.expect(&Tok::RBrace, "to close the block")?;
        self.no_struct_lit = saved;
        Ok(Block { stmts, span: start.to(end) })
    }

    /// A statement ends with a terminator or right before the closing `}`.
    fn end_of_statement(&mut self) -> PResult<()> {
        if self.eat(&Tok::Semi) || self.at(&Tok::RBrace) || self.at(&Tok::Eof) {
            Ok(())
        } else {
            Err(self.error_expected("a new line or `;` after the statement"))
        }
    }

    fn stmt(&mut self) -> PResult<Stmt> {
        let stmt = match self.peek() {
            Tok::Let | Tok::Var => self.let_stmt()?,
            Tok::Return | Tok::Break | Tok::Continue => self.jump_stmt()?,
            Tok::For => return self.for_stmt(),
            Tok::If => {
                // `if` statements end at their closing brace.
                let expr = self.if_expr()?;
                return Ok(Stmt::Expr(expr));
            }
            Tok::Match => {
                // Like `if`, a `match` statement ends at its closing brace.
                let expr = self.match_expr()?;
                return Ok(Stmt::Expr(expr));
            }
            Tok::Try => {
                let expr = self.try_catch()?;
                return Ok(Stmt::Expr(expr));
            }
            Tok::Defer => return Err(unsupported("`defer`", self.span())),
            // Like `if`, these statements end at their closing brace.
            Tok::Scope => {
                let start = self.bump().span;
                let body = self.block()?;
                let span = start.to(body.span);
                return Ok(Stmt::Expr(self.new_expr(ExprKind::Scope(body), span)));
            }
            Tok::Select => return Ok(Stmt::Expr(self.select()?)),
            Tok::Unsafe => return Err(unsupported("`unsafe`", self.span())),
            _ => self.expr_or_assign()?,
        };
        self.end_of_statement()?;
        Ok(stmt)
    }

    /// `return [value]`, `break` or `continue`, without the terminator.
    fn jump_stmt(&mut self) -> PResult<Stmt> {
        let token = self.bump();
        Ok(match token.tok {
            Tok::Return if matches!(self.peek(), Tok::Semi | Tok::RBrace | Tok::Comma) => Stmt::Return(None, token.span),
            Tok::Return => {
                let value = self.expr()?;
                let span = token.span.to(value.span);
                Stmt::Return(Some(value), span)
            }
            Tok::Break => Stmt::Break(token.span),
            _ => Stmt::Continue(token.span),
        })
    }

    fn let_stmt(&mut self) -> PResult<Stmt> {
        let mutable = self.bump().tok == Tok::Var;
        if self.at(&Tok::LParen) {
            return Err(unsupported("tuple destructuring", self.span()));
        }
        let (name, name_span) = self.ident("variable name")?;
        let ty = if self.eat(&Tok::Colon) { Some(self.type_expr()?) } else { None };
        self.expect(&Tok::Assign, "to initialize the variable")?;
        let value = self.expr()?;
        Ok(Stmt::Let { name, name_span, mutable, ty, value })
    }

    fn expr_or_assign(&mut self) -> PResult<Stmt> {
        let target = self.expr()?;
        let op = match self.peek() {
            Tok::Assign => AssignOp::Set,
            Tok::PlusAssign => AssignOp::Add,
            Tok::MinusAssign => AssignOp::Sub,
            Tok::StarAssign => AssignOp::Mul,
            Tok::SlashAssign => AssignOp::Div,
            Tok::PercentAssign => AssignOp::Rem,
            Tok::ChanArrow => {
                self.bump();
                let value = self.expr()?;
                let span = target.span.to(value.span);
                let kind = ExprKind::Send { chan: Box::new(target), value: Box::new(value) };
                return Ok(Stmt::Expr(self.new_expr(kind, span)));
            }
            _ => return Ok(Stmt::Expr(target)),
        };
        self.bump();
        let value = self.expr()?;
        Ok(Stmt::Assign { target, op, value })
    }

    fn for_stmt(&mut self) -> PResult<Stmt> {
        self.expect(&Tok::For, "")?;
        let kind = if self.at(&Tok::LBrace) {
            ForKind::Infinite
        } else if matches!(self.peek(), Tok::Ident(_)) && self.peek_at(1) == &Tok::In {
            let (var, var_span) = self.ident("loop variable")?;
            self.bump(); // in
            let owned = self.eat(&Tok::Own);
            let saved = std::mem::replace(&mut self.no_struct_lit, true);
            let first = self.expr()?;
            let kind = if !owned && self.eat(&Tok::DotDot) {
                let end = self.expr()?;
                ForKind::Range { var, var_span, start: first, end }
            } else {
                ForKind::Each { var, var_span, owned, iter: first }
            };
            self.no_struct_lit = saved;
            kind
        } else if self.at(&Tok::Mut) {
            return Err(unsupported("`for mut` loops", self.span()));
        } else {
            let saved = std::mem::replace(&mut self.no_struct_lit, true);
            let cond = self.expr()?;
            self.no_struct_lit = saved;
            ForKind::Cond(cond)
        };
        let body = self.block()?;
        Ok(Stmt::For(ForStmt { kind, body }))
    }

    // ------------------------------------------------------------ expressions

    fn expr(&mut self) -> PResult<Expr> {
        let mut value = self.binary(0)?;
        // `or` binds loosest: `read() or 0 + 1` is `read() or (0 + 1)`.
        while self.at(&Tok::Or) {
            self.bump();
            let is_handler = !self.no_struct_lit
                && matches!(self.peek(), Tok::Ident(name) if name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_'))
                && self.peek_at(1) == &Tok::LBrace;
            let (binding, handler, end) = if is_handler {
                let binding = self.ident("error name")?;
                let block = self.block()?;
                let end = block.span;
                (Some(binding), OrHandler::Block(block), end)
            } else {
                let fallback = self.binary(0)?;
                let end = fallback.span;
                (None, OrHandler::Value(Box::new(fallback)), end)
            };
            let span = value.span.to(end);
            value = self.new_expr(ExprKind::Or { value: Box::new(value), binding, handler }, span);
        }
        Ok(value)
    }

    fn binary(&mut self, min_prec: u8) -> PResult<Expr> {
        let mut left = self.unary()?;
        loop {
            let Some((op, prec)) = binop(self.peek()) else { break };
            if prec < min_prec {
                break;
            }
            self.bump();
            let right = self.binary(prec + 1)?;
            let span = left.span.to(right.span);
            left = self.new_expr(ExprKind::Binary(op, Box::new(left), Box::new(right)), span);
        }
        Ok(left)
    }

    fn unary(&mut self) -> PResult<Expr> {
        let op = match self.peek() {
            Tok::Minus => UnOp::Neg,
            Tok::Bang => UnOp::Not,
            Tok::ChanArrow => {
                let start = self.bump().span;
                let operand = self.unary()?;
                let span = start.to(operand.span);
                return Ok(self.new_expr(ExprKind::Recv(Box::new(operand)), span));
            }
            _ => return self.postfix(),
        };
        let start = self.bump().span;
        // `-<literal>` is a negative literal, so the minimum `int` can be written.
        if let (UnOp::Neg, Tok::Int(magnitude)) = (op, self.peek().clone()) {
            if !matches!(self.peek_at(1), Tok::Dot) {
                let end = self.bump().span;
                let value = -(magnitude as i128);
                return Ok(self.new_expr(ExprKind::Int(value as i64), start.to(end)));
            }
        }
        let operand = self.unary()?;
        let span = start.to(operand.span);
        Ok(self.new_expr(ExprKind::Unary(op, Box::new(operand)), span))
    }

    fn postfix(&mut self) -> PResult<Expr> {
        let mut expr = self.primary()?;
        loop {
            match self.peek() {
                Tok::Dot => {
                    self.bump();
                    let (field, field_span) = self.ident("field or method name after `.`")?;
                    if self.at(&Tok::LParen) {
                        let (args, end) = self.args()?;
                        let span = expr.span.to(end);
                        let kind = ExprKind::MethodCall { receiver: Box::new(expr), method: field, method_span: field_span, args };
                        expr = self.new_expr(kind, span);
                        continue;
                    }
                    let span = expr.span.to(field_span);
                    expr = self.new_expr(ExprKind::Field(Box::new(expr), field, field_span), span);
                }
                Tok::LParen => return Err(unsupported("calling an expression", self.span())),
                Tok::LBracket => {
                    self.bump();
                    let saved = std::mem::replace(&mut self.no_struct_lit, false);
                    let index = self.expr()?;
                    self.no_struct_lit = saved;
                    if self.at(&Tok::DotDot) {
                        return Err(unsupported("slicing with `[a..b]`", self.span())
                            .with_help("for strings, use `s.slice(a, b)`"));
                    }
                    let end = self.expect(&Tok::RBracket, "to close the index")?;
                    let span = expr.span.to(end);
                    expr = self.new_expr(ExprKind::Index(Box::new(expr), Box::new(index)), span);
                }
                Tok::Question => {
                    let end = self.bump().span;
                    let span = expr.span.to(end);
                    expr = self.new_expr(ExprKind::Propagate(Box::new(expr)), span);
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn primary(&mut self) -> PResult<Expr> {
        let span = self.span();
        match self.peek().clone() {
            Tok::Int(v) => {
                self.bump();
                let value = i64::try_from(v)
                    .map_err(|_| Diag::new("integer literal is too large for `int`", span))?;
                Ok(self.new_expr(ExprKind::Int(value), span))
            }
            Tok::True | Tok::False => {
                let value = self.bump().tok == Tok::True;
                Ok(self.new_expr(ExprKind::Bool(value), span))
            }
            Tok::Str(parts) => {
                self.bump();
                self.string(parts, span)
            }
            Tok::Ident(name) => {
                self.bump();
                if self.at(&Tok::LParen) {
                    return self.call(name, span, Vec::new());
                }
                let is_type_name = name.starts_with(|c: char| c.is_ascii_uppercase());
                if self.at(&Tok::LBracket) {
                    // `f[int](x)`, `Stack[int]{}` or `Tree[int].Leaf`; anything else is indexing.
                    if let Some((type_args, end)) = self.speculative_type_args() {
                        if self.at(&Tok::LParen) {
                            return self.call(name, span, type_args);
                        }
                        if is_type_name && !self.no_struct_lit && self.at(&Tok::LBrace) {
                            return self.struct_lit(name, span, type_args);
                        }
                        if is_type_name && self.at(&Tok::Dot) {
                            return Ok(self.new_expr(ExprKind::TypePath(name, type_args), span.to(end)));
                        }
                        self.pos = self.type_args_start;
                    }
                }
                if is_type_name && !self.no_struct_lit && self.at(&Tok::LBrace) {
                    return self.struct_lit(name, span, Vec::new());
                }
                Ok(self.new_expr(ExprKind::Ident(name), span))
            }
            Tok::LParen => {
                self.bump();
                let saved = std::mem::replace(&mut self.no_struct_lit, false);
                let inner = self.expr()?;
                self.no_struct_lit = saved;
                if self.at(&Tok::Comma) {
                    return Err(unsupported("tuples", self.span()));
                }
                self.expect(&Tok::RParen, "to close the parenthesis")?;
                Ok(inner)
            }
            Tok::If => self.if_expr(),
            Tok::None => {
                self.bump();
                Ok(self.new_expr(ExprKind::None, span))
            }
            Tok::Match => self.match_expr(),
            Tok::Try => self.try_catch(),
            Tok::LBrace => self.map_lit(),
            Tok::Fn => self.closure(),
            Tok::LBracket => self.list_lit(),
            Tok::Spawn => self.spawn(),
            Tok::Chan => {
                self.bump();
                let (mut items, _) = self.type_args()?;
                if items.len() != 1 {
                    return Err(Diag::new("`chan` takes one type: `chan[T]()`", span));
                }
                self.expect(&Tok::LParen, "after the channel type: `chan[T]()` or `chan[T](capacity)`")?;
                let cap = if self.at(&Tok::RParen) { None } else { Some(Box::new(self.expr()?)) };
                let end = self.expect(&Tok::RParen, "to close the channel capacity")?;
                Ok(self.new_expr(ExprKind::ChanNew { item: items.pop().unwrap(), cap }, span.to(end)))
            }
            _ => Err(self.error_expected("an expression")),
        }
    }

    fn call(&mut self, callee: String, callee_span: Span, type_args: Vec<TypeExpr>) -> PResult<Expr> {
        let (args, end) = self.args()?;
        Ok(self.new_expr(ExprKind::Call { callee, callee_span, type_args, args }, callee_span.to(end)))
    }

    /// `[T, U: Bound]` after a declaration name, if present.
    fn type_params(&mut self) -> PResult<Vec<TypeParam>> {
        let mut params = Vec::new();
        if !self.eat(&Tok::LBracket) {
            return Ok(params);
        }
        loop {
            let (name, span) = self.ident("a type parameter name")?;
            let mut bounds = Vec::new();
            if self.eat(&Tok::Colon) {
                loop {
                    bounds.push(self.base_type()?);
                    if !self.eat(&Tok::Plus) {
                        break;
                    }
                }
            }
            params.push(TypeParam { name, bounds, span });
            if !self.eat(&Tok::Comma) || self.at(&Tok::RBracket) {
                break;
            }
        }
        self.expect(&Tok::RBracket, "to close the type parameters")?;
        Ok(params)
    }

    /// `[T, U]` after a generic type name; returns the span of the `]`.
    fn type_args(&mut self) -> PResult<(Vec<TypeExpr>, Span)> {
        self.expect(&Tok::LBracket, "")?;
        let mut args = Vec::new();
        loop {
            args.push(self.type_expr()?);
            if !self.eat(&Tok::Comma) || self.at(&Tok::RBracket) {
                break;
            }
        }
        let end = self.expect(&Tok::RBracket, "to close the type arguments")?;
        Ok((args, end))
    }

    /// Tries to read `[types]` at the cursor. On failure the cursor is restored;
    /// on success `type_args_start` remembers where it started, so the caller
    /// can still back off.
    fn speculative_type_args(&mut self) -> Option<(Vec<TypeExpr>, Span)> {
        let start = self.pos;
        self.type_args_start = start;
        match self.type_args() {
            Ok(result) if result.0.iter().all(looks_like_type) => Some(result),
            _ => {
                self.pos = start;
                None
            }
        }
    }

    /// Parses `(arg, mut arg, ...)` and returns the span of the closing `)`.
    fn args(&mut self) -> PResult<(Vec<Arg>, Span)> {
        self.expect(&Tok::LParen, "")?;
        let saved = std::mem::replace(&mut self.no_struct_lit, false);
        let mut args = Vec::new();
        while !self.at(&Tok::RParen) {
            let mut_mark = self.eat(&Tok::Mut);
            let expr = self.expr()?;
            args.push(Arg { mut_mark, expr });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        let end = self.expect(&Tok::RParen, "to close the argument list")?;
        self.no_struct_lit = saved;
        Ok((args, end))
    }

    /// `{key: value, ...}`; `{}` is the empty map.
    fn map_lit(&mut self) -> PResult<Expr> {
        let start = self.expect(&Tok::LBrace, "")?;
        let saved = std::mem::replace(&mut self.no_struct_lit, false);
        let mut entries = Vec::new();
        loop {
            while self.eat(&Tok::Semi) || self.eat(&Tok::Comma) {}
            if self.at(&Tok::RBrace) {
                break;
            }
            let key = self.expr()?;
            self.expect(&Tok::Colon, "between a map key and its value")?;
            let value = self.expr()?;
            entries.push((key, value));
            if !matches!(self.peek(), Tok::Semi | Tok::Comma | Tok::RBrace) {
                return Err(self.error_expected("`,` or `}` after the map entry"));
            }
        }
        let end = self.expect(&Tok::RBrace, "to close the map")?;
        self.no_struct_lit = saved;
        Ok(self.new_expr(ExprKind::Map(entries), start.to(end)))
    }

    fn try_catch(&mut self) -> PResult<Expr> {
        let start = self.expect(&Tok::Try, "")?;
        let body = self.block()?;
        self.expect(&Tok::Catch, "after the `try` block")?;
        let binding = self.ident("a name for the error after `catch`")?;
        let handler = self.block()?;
        let span = start.to(handler.span);
        Ok(self.new_expr(ExprKind::TryCatch { body, binding, handler }, span))
    }

    fn list_lit(&mut self) -> PResult<Expr> {
        let start = self.expect(&Tok::LBracket, "")?;
        let saved = std::mem::replace(&mut self.no_struct_lit, false);
        let mut items = Vec::new();
        while !self.at(&Tok::RBracket) {
            items.push(self.expr()?);
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        let end = self.expect(&Tok::RBracket, "to close the list")?;
        self.no_struct_lit = saved;
        Ok(self.new_expr(ExprKind::List(items), start.to(end)))
    }

    /// `spawn { ... }` or `spawn f(x)`, which is `spawn { return f(x) }`.
    fn spawn(&mut self) -> PResult<Expr> {
        let start = self.expect(&Tok::Spawn, "")?;
        let body = if self.at(&Tok::LBrace) {
            self.block()?
        } else {
            let call = self.postfix()?;
            if !matches!(call.kind, ExprKind::Call { .. } | ExprKind::MethodCall { .. }) {
                return Err(Diag::new("`spawn` takes a block or a call", call.span)
                    .with_help("write `spawn { ... }` or `spawn f(x)`"));
            }
            let span = call.span;
            Block { stmts: vec![Stmt::Return(Some(call), span)], span }
        };
        let span = start.to(body.span);
        let closure = Closure { params: Vec::new(), escapes: None, ret: None, body };
        Ok(self.new_expr(ExprKind::Spawn(Box::new(closure)), span))
    }

    /// `select { msg = <-a => ..., b <- v => ..., after(ms) => ... }`
    fn select(&mut self) -> PResult<Expr> {
        let start = self.expect(&Tok::Select, "")?;
        self.expect(&Tok::LBrace, "to open the select cases")?;
        let mut arms = Vec::new();
        loop {
            while self.eat(&Tok::Semi) || self.eat(&Tok::Comma) {}
            if self.at(&Tok::RBrace) {
                break;
            }
            let case_start = self.span();
            let kind = match (self.peek().clone(), self.peek_at(1).clone()) {
                (Tok::Ident(_), Tok::Assign) => {
                    let binding = self.ident("variable name")?;
                    self.bump();
                    self.expect(&Tok::ChanArrow, "to receive: `name = <-channel`")?;
                    SelectKind::Recv { binding: Some(binding), chan: self.expr()? }
                }
                (Tok::ChanArrow, _) => {
                    self.bump();
                    SelectKind::Recv { binding: None, chan: self.expr()? }
                }
                (Tok::Ident(name), Tok::LParen) if name == "after" => {
                    self.bump();
                    self.bump();
                    let ms = self.expr()?;
                    self.expect(&Tok::RParen, "to close `after(milliseconds)`")?;
                    SelectKind::After(ms)
                }
                _ => {
                    let chan = self.expr()?;
                    self.expect(&Tok::ChanArrow, "in a select case: `msg = <-ch`, `ch <- value` or `after(ms)`")?;
                    SelectKind::Send { chan, value: self.expr()? }
                }
            };
            self.expect(&Tok::FatArrow, "after the select case")?;
            let body = if self.at(&Tok::LBrace) {
                ArmBody::Block(self.block()?)
            } else if matches!(self.peek(), Tok::Return | Tok::Break | Tok::Continue) {
                let span = self.span();
                ArmBody::Block(Block { stmts: vec![self.jump_stmt()?], span })
            } else {
                ArmBody::Expr(self.expr()?)
            };
            let span = case_start.to(self.tokens[self.pos.saturating_sub(1)].span);
            arms.push(SelectArm { kind, body, span });
            if !matches!(self.peek(), Tok::Semi | Tok::Comma | Tok::RBrace) {
                return Err(self.error_expected("a new line or `,` after the select case"));
            }
        }
        let end = self.expect(&Tok::RBrace, "to close the select")?;
        Ok(self.new_expr(ExprKind::Select(arms), start.to(end)))
    }

    fn match_expr(&mut self) -> PResult<Expr> {
        let start = self.expect(&Tok::Match, "")?;
        let saved = std::mem::replace(&mut self.no_struct_lit, true);
        let scrutinee = self.expr()?;
        self.no_struct_lit = false;
        self.expect(&Tok::LBrace, "to open the match arms")?;
        let mut arms = Vec::new();
        loop {
            while self.eat(&Tok::Semi) || self.eat(&Tok::Comma) {}
            if self.at(&Tok::RBrace) {
                break;
            }
            let pattern = self.pattern()?;
            self.expect(&Tok::FatArrow, "after the pattern")?;
            let body = if self.at(&Tok::LBrace) {
                ArmBody::Block(self.block()?)
            } else if matches!(self.peek(), Tok::Return | Tok::Break | Tok::Continue) {
                let span = self.span();
                ArmBody::Block(Block { stmts: vec![self.jump_stmt()?], span })
            } else {
                ArmBody::Expr(self.expr()?)
            };
            arms.push(Arm { pattern, body });
            if !matches!(self.peek(), Tok::Semi | Tok::Comma | Tok::RBrace) {
                return Err(self.error_expected("a new line or `,` after the match arm"));
            }
        }
        let end = self.expect(&Tok::RBrace, "to close the match")?;
        self.no_struct_lit = saved;
        let kind = ExprKind::Match { scrutinee: Box::new(scrutinee), arms };
        Ok(self.new_expr(kind, start.to(end)))
    }

    fn pattern(&mut self) -> PResult<Pattern> {
        let start = self.span();
        let kind = match self.peek().clone() {
            Tok::Ident(name) if name == "_" => {
                self.bump();
                PatternKind::Wildcard
            }
            Tok::Ident(name) => {
                self.bump();
                if self.at(&Tok::Dot) {
                    return Err(Diag::new("patterns use the variant name alone", start)
                        .with_help(format!("write the variant without `{name}.`")));
                }
                let bindings = if self.eat(&Tok::LParen) {
                    let mut bindings = Vec::new();
                    while !self.at(&Tok::RParen) {
                        if !matches!(self.peek(), Tok::Ident(_)) {
                            return Err(unsupported("nested patterns", self.span())
                                .with_help("bind the field to a name and `match` on it"));
                        }
                        bindings.push(self.ident("binding name")?);
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                    }
                    self.expect(&Tok::RParen, "to close the pattern")?;
                    Some(bindings)
                } else {
                    None
                };
                PatternKind::Variant { name, bindings }
            }
            Tok::Int(v) => {
                self.bump();
                PatternKind::Int(i64::try_from(v).map_err(|_| Diag::new("integer literal is too large for `int`", start))?)
            }
            Tok::Minus => {
                self.bump();
                match self.peek().clone() {
                    Tok::Int(v) => {
                        self.bump();
                        PatternKind::Int(-(v as i128) as i64)
                    }
                    _ => return Err(self.error_expected("an integer after `-` in a pattern")),
                }
            }
            Tok::True | Tok::False => PatternKind::Bool(self.bump().tok == Tok::True),
            Tok::Str(parts) => {
                self.bump();
                match parts.as_slice() {
                    [StrPart::Text(text)] => PatternKind::Str(text.clone()),
                    _ => return Err(Diag::new("string patterns cannot use interpolation", start)),
                }
            }
            _ => return Err(self.error_expected("a pattern (a variant, a literal or `_`)")),
        };
        Ok(Pattern { kind, span: start.to(self.tokens[self.pos.saturating_sub(1)].span) })
    }

    fn struct_lit(&mut self, name: String, name_span: Span, type_args: Vec<TypeExpr>) -> PResult<Expr> {
        self.expect(&Tok::LBrace, "")?;
        let mut fields = Vec::new();
        loop {
            while self.eat(&Tok::Semi) || self.eat(&Tok::Comma) {}
            if self.at(&Tok::RBrace) {
                break;
            }
            let (field, field_span) = self.ident("field name")?;
            self.expect(&Tok::Colon, "after the field name")?;
            let value = self.expr()?;
            let span = field_span.to(value.span);
            fields.push(FieldInit { name: field, value, span });
            if !matches!(self.peek(), Tok::Semi | Tok::Comma | Tok::RBrace) {
                return Err(self.error_expected("`,` or `}` after the field value"));
            }
        }
        let end = self.expect(&Tok::RBrace, "to close the struct literal")?;
        Ok(self.new_expr(ExprKind::StructLit { name, type_args, fields }, name_span.to(end)))
    }

    fn if_expr(&mut self) -> PResult<Expr> {
        let start = self.expect(&Tok::If, "")?;
        let binding = if self.eat(&Tok::Let) {
            let binding = self.ident("a name after `if let`")?;
            self.expect(&Tok::Assign, "after the `if let` name")?;
            Some(binding)
        } else {
            None
        };
        let saved = std::mem::replace(&mut self.no_struct_lit, true);
        let cond = self.expr()?;
        self.no_struct_lit = saved;
        let then = self.block()?;
        let mut end = then.span;
        let otherwise = if self.eat(&Tok::Else) {
            if self.at(&Tok::If) {
                let nested = self.if_expr()?;
                end = nested.span;
                Some(Box::new(Else::If(nested)))
            } else {
                let block = self.block()?;
                end = block.span;
                Some(Box::new(Else::Block(block)))
            }
        } else {
            None
        };
        Ok(self.new_expr(
            ExprKind::If { binding, cond: Box::new(cond), then, otherwise },
            start.to(end),
        ))
    }

    /// Builds a string literal, parsing each interpolated `{expr}`.
    fn string(&mut self, parts: Vec<StrPart>, span: Span) -> PResult<Expr> {
        let mut segments = Vec::new();
        for part in parts {
            match part {
                StrPart::Text(text) => segments.push(StrSegment::Text(text)),
                StrPart::Code(code, offset) => {
                    let tokens = lexer::lex_at(&code, offset)?;
                    let mut sub = Parser { tokens, pos: 0, type_args_start: 0, next_id: self.next_id, no_struct_lit: false, docs: Default::default() };
                    let expr = sub.expr()?;
                    sub.skip_semis();
                    if !sub.at(&Tok::Eof) {
                        return Err(sub.error_expected("`}` to close the interpolation"));
                    }
                    self.next_id = sub.next_id;
                    segments.push(StrSegment::Expr(expr));
                }
            }
        }
        Ok(self.new_expr(ExprKind::Str(segments), span))
    }
}

/// Whether a parsed type argument looks like a type rather than an index:
/// built-in type names and capitalised names do (`int`, `T`, `Pair[A, B]`,
/// `[]str`); other lowercase names do not (`i` in `items[i].x`).
fn looks_like_type(ty: &TypeExpr) -> bool {
    let type_name = |n: &str| matches!(n, "int" | "bool" | "str") || n.starts_with(|c: char| c.is_ascii_uppercase());
    match &ty.kind {
        TypeKind::Named(n) => type_name(n),
        TypeKind::App(n, args) => type_name(n) && args.iter().all(looks_like_type),
        TypeKind::List(t) | TypeKind::Optional(t) => looks_like_type(t),
        TypeKind::Result(t, e) => t.as_deref().is_none_or(looks_like_type) && e.as_deref().is_none_or(looks_like_type),
        TypeKind::Map(k, v) => looks_like_type(k) && looks_like_type(v),
        TypeKind::Fn(..) => true,
    }
}

fn binop(tok: &Tok) -> Option<(BinOp, u8)> {
    Some(match tok {
        Tok::OrOr => (BinOp::Or, 1),
        Tok::AndAnd => (BinOp::And, 2),
        Tok::EqEq => (BinOp::Eq, 3),
        Tok::NotEq => (BinOp::Ne, 3),
        Tok::Lt => (BinOp::Lt, 3),
        Tok::LtEq => (BinOp::Le, 3),
        Tok::Gt => (BinOp::Gt, 3),
        Tok::GtEq => (BinOp::Ge, 3),
        Tok::QuestionQuestion => (BinOp::Coalesce, 4),
        Tok::Plus => (BinOp::Add, 5),
        Tok::Minus => (BinOp::Sub, 5),
        Tok::Star => (BinOp::Mul, 6),
        Tok::Slash => (BinOp::Div, 6),
        Tok::Percent => (BinOp::Rem, 6),
        _ => return None,
    })
}

fn describe_plain(tok: &Tok) -> String {
    tok.describe().trim_matches('`').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(src: &str) -> Program {
        parse(src).unwrap_or_else(|d| panic!("parse failed: {}", d.message))
    }

    fn main_body(src: &str) -> Vec<Stmt> {
        let program = parse_ok(src);
        match &program.items[0] {
            Item::Fn(f) => f.body.stmts.clone(),
            _ => panic!("expected fn"),
        }
    }

    #[test]
    fn precedence_climbs() {
        let stmts = main_body("fn main() { let x = 1 + 2 * 3 == 7 && true }");
        let Stmt::Let { value, .. } = &stmts[0] else { panic!() };
        let ExprKind::Binary(BinOp::And, left, _) = &value.kind else { panic!("top is &&") };
        let ExprKind::Binary(BinOp::Eq, sum, _) = &left.kind else { panic!("then ==") };
        let ExprKind::Binary(BinOp::Add, _, product) = &sum.kind else { panic!("then +") };
        assert!(matches!(product.kind, ExprKind::Binary(BinOp::Mul, _, _)));
    }

    #[test]
    fn struct_literal_not_parsed_in_if_header() {
        let stmts = main_body("fn main() {\n if Ready { print(1) }\n}");
        let Stmt::Expr(Expr { kind: ExprKind::If { cond, .. }, .. }) = &stmts[0] else { panic!() };
        assert!(matches!(cond.kind, ExprKind::Ident(_)));
    }

    #[test]
    fn multiline_struct_decl_and_literal() {
        let program = parse_ok(
            "struct User {\n  name: str\n  age: int\n}\nfn main() {\n let u = User{\n  name: \"a\",\n  age: 3\n }\n}",
        );
        let Item::Struct(s) = &program.items[0] else { panic!() };
        assert_eq!(s.fields.len(), 2);
    }

    #[test]
    fn interpolation_is_parsed() {
        let stmts = main_body("fn main() { print(\"a {1 + 2} b\") }");
        let Stmt::Expr(Expr { kind: ExprKind::Call { args, .. }, .. }) = &stmts[0] else { panic!() };
        let ExprKind::Str(segments) = &args[0].expr.kind else { panic!() };
        assert_eq!(segments.len(), 3);
        assert!(matches!(&segments[1], StrSegment::Expr(_)));
    }

    #[test]
    fn mut_argument_and_param() {
        let program = parse_ok("fn inc(n: mut int) { n += 1 }\nfn main() { var x = 1\n inc(mut x) }");
        let Item::Fn(inc) = &program.items[0] else { panic!() };
        assert_eq!(inc.params[0].mode, Mode::Mut);
    }

    #[test]
    fn reports_unsupported_features() {
        let err = parse("fn main() { defer work() }").unwrap_err();
        assert!(err.message.contains("not supported in Lu0"));
    }
}
