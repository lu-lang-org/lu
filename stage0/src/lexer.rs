//! Lexer: turns source text into tokens.
//!
//! Statement terminators are inserted automatically at the end of a line,
//! following Go's rule: a newline ends a statement when the last token on the
//! line can end one (an identifier, a literal, `)`, `]`, `}`, `return`...).
//! No terminator is inserted while inside `(...)` or `[...]`.

use crate::diag::{Diag, Span};

#[derive(Debug, Clone, PartialEq)]
pub enum StrPart {
    Text(String),
    /// Source of an interpolated expression and its byte offset in the file.
    Code(String, usize),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Ident(String),
    /// Magnitude of an integer literal; up to 2^63 so that `-9223372036854775808` works.
    Int(u64),
    Str(Vec<StrPart>),

    // Keywords
    Fn,
    Let,
    Var,
    Const,
    Struct,
    Enum,
    Interface,
    Type,
    Pub,
    Import,
    If,
    Else,
    For,
    In,
    Match,
    Return,
    Break,
    Continue,
    Defer,
    Spawn,
    Scope,
    Select,
    Chan,
    Own,
    Mut,
    Copy,
    Unsafe,
    Or,
    True,
    False,
    None,
    Tool,
    Agent,
    Uses,
    Test,
    Try,
    Catch,

    // Punctuation
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    Dot,
    DotDot,
    Arrow,
    FatArrow,
    Question,
    QuestionQuestion,
    ChanArrow,

    // Operators
    Assign,
    PlusAssign,
    MinusAssign,
    StarAssign,
    SlashAssign,
    PercentAssign,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    EqEq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    AndAnd,
    OrOr,

    /// Statement terminator (explicit `;` or an inserted newline).
    Semi,
    Eof,
}

impl Tok {
    pub fn describe(&self) -> String {
        match self {
            Tok::Ident(name) => format!("identifier `{name}`"),
            Tok::Int(v) => format!("integer `{v}`"),
            Tok::Str(_) => "string literal".to_string(),
            Tok::Semi => "end of statement".to_string(),
            Tok::Eof => "end of file".to_string(),
            other => format!("`{}`", other.text()),
        }
    }

    fn text(&self) -> &'static str {
        match self {
            Tok::Fn => "fn",
            Tok::Let => "let",
            Tok::Var => "var",
            Tok::Const => "const",
            Tok::Struct => "struct",
            Tok::Enum => "enum",
            Tok::Interface => "interface",
            Tok::Type => "type",
            Tok::Pub => "pub",
            Tok::Import => "import",
            Tok::If => "if",
            Tok::Else => "else",
            Tok::For => "for",
            Tok::In => "in",
            Tok::Match => "match",
            Tok::Return => "return",
            Tok::Break => "break",
            Tok::Continue => "continue",
            Tok::Defer => "defer",
            Tok::Spawn => "spawn",
            Tok::Scope => "scope",
            Tok::Select => "select",
            Tok::Chan => "chan",
            Tok::Own => "own",
            Tok::Mut => "mut",
            Tok::Copy => "copy",
            Tok::Unsafe => "unsafe",
            Tok::Or => "or",
            Tok::True => "true",
            Tok::False => "false",
            Tok::None => "none",
            Tok::Tool => "tool",
            Tok::Agent => "agent",
            Tok::Uses => "uses",
            Tok::Test => "test",
            Tok::Try => "try",
            Tok::Catch => "catch",
            Tok::LParen => "(",
            Tok::RParen => ")",
            Tok::LBrace => "{",
            Tok::RBrace => "}",
            Tok::LBracket => "[",
            Tok::RBracket => "]",
            Tok::Comma => ",",
            Tok::Colon => ":",
            Tok::Dot => ".",
            Tok::DotDot => "..",
            Tok::Arrow => "->",
            Tok::FatArrow => "=>",
            Tok::Question => "?",
            Tok::QuestionQuestion => "??",
            Tok::ChanArrow => "<-",
            Tok::Assign => "=",
            Tok::PlusAssign => "+=",
            Tok::MinusAssign => "-=",
            Tok::StarAssign => "*=",
            Tok::SlashAssign => "/=",
            Tok::PercentAssign => "%=",
            Tok::Plus => "+",
            Tok::Minus => "-",
            Tok::Star => "*",
            Tok::Slash => "/",
            Tok::Percent => "%",
            Tok::Bang => "!",
            Tok::EqEq => "==",
            Tok::NotEq => "!=",
            Tok::Lt => "<",
            Tok::LtEq => "<=",
            Tok::Gt => ">",
            Tok::GtEq => ">=",
            Tok::AndAnd => "&&",
            Tok::OrOr => "||",
            Tok::Ident(_) | Tok::Int(_) | Tok::Str(_) | Tok::Semi | Tok::Eof => "",
        }
    }

    /// Whether a newline after this token ends the statement.
    fn ends_statement(&self) -> bool {
        matches!(
            self,
            Tok::Ident(_)
                | Tok::Int(_)
                | Tok::Str(_)
                | Tok::True
                | Tok::False
                | Tok::None
                | Tok::Return
                | Tok::Break
                | Tok::Continue
                | Tok::RParen
                | Tok::RBracket
                | Tok::RBrace
                | Tok::Question
                | Tok::Bang // a fallible type such as `int!` can end a line
        )
    }
}

fn keyword(word: &str) -> Option<Tok> {
    Some(match word {
        "fn" => Tok::Fn,
        "let" => Tok::Let,
        "var" => Tok::Var,
        "const" => Tok::Const,
        "struct" => Tok::Struct,
        "enum" => Tok::Enum,
        "interface" => Tok::Interface,
        "type" => Tok::Type,
        "pub" => Tok::Pub,
        "import" => Tok::Import,
        "if" => Tok::If,
        "else" => Tok::Else,
        "for" => Tok::For,
        "in" => Tok::In,
        "match" => Tok::Match,
        "return" => Tok::Return,
        "break" => Tok::Break,
        "continue" => Tok::Continue,
        "defer" => Tok::Defer,
        "spawn" => Tok::Spawn,
        "scope" => Tok::Scope,
        "select" => Tok::Select,
        "chan" => Tok::Chan,
        "own" => Tok::Own,
        "mut" => Tok::Mut,
        "copy" => Tok::Copy,
        "unsafe" => Tok::Unsafe,
        "or" => Tok::Or,
        "true" => Tok::True,
        "false" => Tok::False,
        "none" => Tok::None,
        "tool" => Tok::Tool,
        "agent" => Tok::Agent,
        "uses" => Tok::Uses,
        "test" => Tok::Test,
        "try" => Tok::Try,
        "catch" => Tok::Catch,
        _ => return None,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}

struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    /// Offset added to every span (used when lexing interpolated code).
    base: usize,
    tokens: Vec<Token>,
    /// Open brackets: `(`, `[` or `{`.
    nesting: Vec<u8>,
}

pub fn lex(src: &str) -> Result<Vec<Token>, Diag> {
    lex_at(src, 0)
}

/// Lexes `src` as if it started at byte `base` of the original file.
pub fn lex_at(src: &str, base: usize) -> Result<Vec<Token>, Diag> {
    let mut lexer = Lexer {
        src,
        bytes: src.as_bytes(),
        pos: 0,
        base,
        tokens: Vec::new(),
        nesting: Vec::new(),
    };
    lexer.run()?;
    Ok(lexer.tokens)
}

impl<'a> Lexer<'a> {
    fn span(&self, start: usize, end: usize) -> Span {
        Span::new(self.base + start, self.base + end)
    }

    fn peek(&self) -> u8 {
        *self.bytes.get(self.pos).unwrap_or(&0)
    }

    fn peek_at(&self, offset: usize) -> u8 {
        *self.bytes.get(self.pos + offset).unwrap_or(&0)
    }

    fn push(&mut self, tok: Tok, start: usize) {
        let span = self.span(start, self.pos);
        self.tokens.push(Token { tok, span });
    }

    fn newline(&mut self, at: usize) {
        let inside_parens = matches!(self.nesting.last(), Some(b'(') | Some(b'['));
        if inside_parens {
            return;
        }
        if let Some(last) = self.tokens.last() {
            if last.tok.ends_statement() {
                let span = self.span(at, at);
                self.tokens.push(Token { tok: Tok::Semi, span });
            }
        }
    }

    fn run(&mut self) -> Result<(), Diag> {
        loop {
            let c = self.peek();
            let start = self.pos;
            match c {
                0 if self.pos >= self.bytes.len() => {
                    self.newline(start);
                    self.push(Tok::Eof, start);
                    return Ok(());
                }
                b'\n' => {
                    self.newline(start);
                    self.pos += 1;
                }
                b' ' | b'\t' | b'\r' => self.pos += 1,
                b'/' if self.peek_at(1) == b'/' => {
                    while self.pos < self.bytes.len() && self.peek() != b'\n' {
                        self.pos += 1;
                    }
                }
                b'/' if self.peek_at(1) == b'*' => self.block_comment()?,
                b'"' => self.string()?,
                b'0'..=b'9' => self.number()?,
                c if c == b'_' || c.is_ascii_alphabetic() => self.ident(),
                _ => self.punct()?,
            }
        }
    }

    fn block_comment(&mut self) -> Result<(), Diag> {
        let start = self.pos;
        self.pos += 2;
        let mut saw_newline = false;
        loop {
            if self.pos >= self.bytes.len() {
                return Err(Diag::new("unterminated block comment", self.span(start, start + 2)));
            }
            if self.peek() == b'*' && self.peek_at(1) == b'/' {
                self.pos += 2;
                break;
            }
            if self.peek() == b'\n' {
                saw_newline = true;
            }
            self.pos += 1;
        }
        if saw_newline {
            self.newline(start);
        }
        Ok(())
    }

    fn ident(&mut self) {
        let start = self.pos;
        while self.peek() == b'_' || self.peek().is_ascii_alphanumeric() {
            self.pos += 1;
        }
        let word = &self.src[start..self.pos];
        let tok = keyword(word).unwrap_or_else(|| Tok::Ident(word.to_string()));
        self.push(tok, start);
    }

    fn number(&mut self) -> Result<(), Diag> {
        let start = self.pos;
        let (radix, digits_start) = if self.peek() == b'0' && matches!(self.peek_at(1), b'x' | b'X') {
            self.pos += 2;
            (16, self.pos)
        } else {
            (10, self.pos)
        };
        while self.peek() == b'_' || self.peek().is_ascii_alphanumeric() {
            self.pos += 1;
        }
        let digits: String = self.src[digits_start..self.pos].chars().filter(|&c| c != '_').collect();
        let span = self.span(start, self.pos);
        if digits.is_empty() {
            return Err(Diag::new("integer literal has no digits", span));
        }
        // Digit by digit, stopping at the first problem: an invalid digit, or a
        // magnitude above 2^63 (the largest one `-<literal>` can use).
        let mut value: u64 = 0;
        for c in digits.chars() {
            let Some(d) = c.to_digit(radix) else {
                let message = format!("invalid integer literal `{}`", &self.src[start..self.pos]);
                return Err(Diag::new(message, span));
            };
            match value.checked_mul(radix as u64).and_then(|v| v.checked_add(d as u64)) {
                Some(v) if v <= 1 << 63 => value = v,
                _ => return Err(Diag::new("integer literal is too large for `int`", span)),
            }
        }
        self.push(Tok::Int(value), start);
        Ok(())
    }

    fn string(&mut self) -> Result<(), Diag> {
        let start = self.pos;
        self.pos += 1; // opening quote
        let mut parts = Vec::new();
        let mut text = String::new();
        loop {
            if self.pos >= self.bytes.len() || self.peek() == b'\n' {
                return Err(Diag::new("unterminated string literal", self.span(start, start + 1)));
            }
            match self.peek() {
                b'"' => {
                    self.pos += 1;
                    break;
                }
                b'\\' => {
                    let esc_start = self.pos;
                    self.pos += 1;
                    let ch = match self.peek() {
                        b'n' => '\n',
                        b't' => '\t',
                        b'r' => '\r',
                        b'0' => '\0',
                        b'\\' => '\\',
                        b'"' => '"',
                        b'{' => '{',
                        b'}' => '}',
                        _ => {
                            return Err(Diag::new(
                                "unknown escape sequence",
                                self.span(esc_start, (self.pos + 1).min(self.bytes.len())),
                            )
                            .with_help("valid escapes are \\n \\t \\r \\0 \\\\ \\\" \\{ \\}"))
                        }
                    };
                    self.pos += 1;
                    text.push(ch);
                }
                b'{' => {
                    if !text.is_empty() {
                        parts.push(StrPart::Text(std::mem::take(&mut text)));
                    }
                    let code = self.interpolation()?;
                    parts.push(code);
                }
                b'}' => {
                    return Err(Diag::new("unmatched `}` in string literal", self.span(self.pos, self.pos + 1))
                        .with_help("write a literal brace as `\\}`"));
                }
                _ => {
                    let ch = self.src[self.pos..].chars().next().unwrap();
                    self.pos += ch.len_utf8();
                    text.push(ch);
                }
            }
        }
        if !text.is_empty() || parts.is_empty() {
            parts.push(StrPart::Text(text));
        }
        self.push(Tok::Str(parts), start);
        Ok(())
    }

    /// Scans `{ code }` inside a string. The cursor is on the `{`.
    fn interpolation(&mut self) -> Result<StrPart, Diag> {
        let open = self.pos;
        self.pos += 1;
        let code_start = self.pos;
        let mut depth = 1;
        loop {
            if self.pos >= self.bytes.len() || self.peek() == b'\n' {
                return Err(Diag::new("unterminated interpolation in string", self.span(open, open + 1)));
            }
            match self.peek() {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                b'"' => self.skip_nested_string(open)?,
                _ => {}
            }
            self.pos += 1;
        }
        let code = self.src[code_start..self.pos].to_string();
        self.pos += 1; // closing brace
        // ASCII whitespace only, like `str.trim()` in Lu.
        if code.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')).is_empty() {
            return Err(Diag::new("empty interpolation in string", self.span(open, self.pos)));
        }
        Ok(StrPart::Code(code, self.base + code_start))
    }

    /// Skips a string literal nested inside an interpolation, leaving the
    /// cursor on its closing quote.
    fn skip_nested_string(&mut self, open: usize) -> Result<(), Diag> {
        self.pos += 1;
        loop {
            if self.pos >= self.bytes.len() || self.peek() == b'\n' {
                return Err(Diag::new("unterminated interpolation in string", self.span(open, open + 1)));
            }
            match self.peek() {
                b'\\' => self.pos += 2,
                b'"' => return Ok(()),
                _ => self.pos += 1,
            }
        }
    }

    fn punct(&mut self) -> Result<(), Diag> {
        let start = self.pos;
        let c = self.peek();
        let next = self.peek_at(1);
        let (tok, len) = match (c, next) {
            (b'(', _) => (Tok::LParen, 1),
            (b')', _) => (Tok::RParen, 1),
            (b'{', _) => (Tok::LBrace, 1),
            (b'}', _) => (Tok::RBrace, 1),
            (b'[', _) => (Tok::LBracket, 1),
            (b']', _) => (Tok::RBracket, 1),
            (b',', _) => (Tok::Comma, 1),
            (b':', _) => (Tok::Colon, 1),
            (b';', _) => (Tok::Semi, 1),
            (b'.', b'.') => (Tok::DotDot, 2),
            (b'.', _) => (Tok::Dot, 1),
            (b'-', b'>') => (Tok::Arrow, 2),
            (b'-', b'=') => (Tok::MinusAssign, 2),
            (b'-', _) => (Tok::Minus, 1),
            (b'=', b'>') => (Tok::FatArrow, 2),
            (b'=', b'=') => (Tok::EqEq, 2),
            (b'=', _) => (Tok::Assign, 1),
            (b'?', b'?') => (Tok::QuestionQuestion, 2),
            (b'?', _) => (Tok::Question, 1),
            (b'<', b'-') => (Tok::ChanArrow, 2),
            (b'<', b'=') => (Tok::LtEq, 2),
            (b'<', _) => (Tok::Lt, 1),
            (b'>', b'=') => (Tok::GtEq, 2),
            (b'>', _) => (Tok::Gt, 1),
            (b'+', b'=') => (Tok::PlusAssign, 2),
            (b'+', _) => (Tok::Plus, 1),
            (b'*', b'=') => (Tok::StarAssign, 2),
            (b'*', _) => (Tok::Star, 1),
            (b'/', b'=') => (Tok::SlashAssign, 2),
            (b'/', _) => (Tok::Slash, 1),
            (b'%', b'=') => (Tok::PercentAssign, 2),
            (b'%', _) => (Tok::Percent, 1),
            (b'!', b'=') => (Tok::NotEq, 2),
            (b'!', _) => (Tok::Bang, 1),
            (b'&', b'&') => (Tok::AndAnd, 2),
            (b'|', b'|') => (Tok::OrOr, 2),
            _ => {
                let ch = self.src[self.pos..].chars().next().unwrap();
                return Err(Diag::new(
                    format!("unexpected character `{ch}`"),
                    self.span(start, start + ch.len_utf8()),
                ));
            }
        };
        self.pos += len;
        match tok {
            Tok::LParen => self.nesting.push(b'('),
            Tok::LBracket => self.nesting.push(b'['),
            Tok::LBrace => self.nesting.push(b'{'),
            Tok::RParen | Tok::RBracket | Tok::RBrace => {
                self.nesting.pop();
            }
            _ => {}
        }
        self.push(tok, start);
        Ok(())
    }
}

/// Escapes bytes for the token dump: quotes, backslashes and control bytes.
pub fn escape(text: &str) -> String {
    let mut out: Vec<u8> = Vec::new();
    for &b in text.as_bytes() {
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b'\r' => out.extend_from_slice(b"\\r"),
            0 => out.extend_from_slice(b"\\0"),
            b if b < 0x20 || b == 0x7f => out.extend_from_slice(format!("\\x{b:02x}").as_bytes()),
            _ => out.push(b), // UTF-8 bytes pass through unchanged
        }
    }
    String::from_utf8(out).expect("escaping keeps UTF-8 valid")
}

/// One line per token, the format shared with the stage1 lexer:
/// `<Kind> <start> <end>[ <payload>]`.
pub fn dump(tokens: &[Token]) -> String {
    let mut out = String::new();
    for t in tokens {
        let debug = format!("{:?}", t.tok);
        let kind = debug.split('(').next().unwrap();
        out.push_str(&format!("{kind} {} {}", t.span.start, t.span.end));
        match &t.tok {
            Tok::Ident(name) => out.push_str(&format!(" {name}")),
            Tok::Int(v) => out.push_str(&format!(" {v}")),
            Tok::Str(parts) => {
                for part in parts {
                    match part {
                        StrPart::Text(text) => out.push_str(&format!(" text:\"{}\"", escape(text))),
                        StrPart::Code(code, offset) => out.push_str(&format!(" code@{offset}:\"{}\"", escape(code))),
                    }
                }
            }
            _ => {}
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(src: &str) -> Vec<Tok> {
        lex(src).unwrap().into_iter().map(|t| t.tok).collect()
    }

    #[test]
    fn inserts_terminators_at_line_end() {
        assert_eq!(
            toks("let x = 1\nx += 2\n"),
            vec![
                Tok::Let,
                Tok::Ident("x".into()),
                Tok::Assign,
                Tok::Int(1),
                Tok::Semi,
                Tok::Ident("x".into()),
                Tok::PlusAssign,
                Tok::Int(2),
                Tok::Semi,
                Tok::Eof,
            ]
        );
    }

    #[test]
    fn no_terminator_after_operator_or_inside_parens() {
        assert_eq!(
            toks("f(a,\n b)\nx = 1 +\n 2"),
            vec![
                Tok::Ident("f".into()),
                Tok::LParen,
                Tok::Ident("a".into()),
                Tok::Comma,
                Tok::Ident("b".into()),
                Tok::RParen,
                Tok::Semi,
                Tok::Ident("x".into()),
                Tok::Assign,
                Tok::Int(1),
                Tok::Plus,
                Tok::Int(2),
                Tok::Semi,
                Tok::Eof,
            ]
        );
    }

    #[test]
    fn splits_interpolated_strings() {
        let tokens = lex(r#""hi {name}, \{x\}""#).unwrap();
        assert_eq!(
            tokens[0].tok,
            Tok::Str(vec![
                StrPart::Text("hi ".into()),
                StrPart::Code("name".into(), 5),
                StrPart::Text(", {x}".into()),
            ])
        );
    }

    #[test]
    fn interpolation_may_contain_strings() {
        let tokens = lex(r#""{f("}")}""#).unwrap();
        assert_eq!(tokens[0].tok, Tok::Str(vec![StrPart::Code(r#"f("}")"#.into(), 2)]));
    }

    #[test]
    fn rejects_huge_integers() {
        let err = lex("99999999999999999999").unwrap_err();
        assert!(err.message.contains("too large"));
    }

    #[test]
    fn hex_and_underscores() {
        assert_eq!(toks("0xff 1_000"), vec![Tok::Int(255), Tok::Int(1000), Tok::Semi, Tok::Eof]);
    }
}
