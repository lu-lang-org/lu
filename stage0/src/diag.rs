//! Diagnostics: source spans and human-readable error reports.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Span {
        Span { start, end }
    }

    pub fn to(self, other: Span) -> Span {
        Span::new(self.start.min(other.start), self.end.max(other.end))
    }
}

#[derive(Debug, Clone)]
pub struct Diag {
    pub message: String,
    pub span: Span,
    pub help: Option<String>,
    /// A related place, shown after the error: "`x` moved here".
    pub note: Option<(Span, String)>,
}

impl Diag {
    pub fn new(message: impl Into<String>, span: Span) -> Diag {
        Diag { message: message.into(), span, help: None, note: None }
    }

    pub fn with_help(mut self, help: impl Into<String>) -> Diag {
        self.help = Some(help.into());
        self
    }

    pub fn with_note(mut self, span: Span, message: impl Into<String>) -> Diag {
        self.note = Some((span, message.into()));
        self
    }
}

/// Returns the 1-based line and column of a byte offset.
pub fn line_col(src: &str, offset: usize) -> (usize, usize) {
    let offset = offset.min(src.len());
    let before = &src[..offset];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let col = src[line_start..offset].chars().count() + 1;
    (line, col)
}

/// Renders a diagnostic in the style:
///
/// ```text
/// error: message
///   --> file.lu:3:5
///    |
///  3 |     print(x)
///    |           ^
/// ```
pub fn render(diag: &Diag, path: &str, src: &str) -> String {
    let mut out = format!("error: {}\n", diag.message);
    out.push_str(&snippet(diag.span, path, src));
    if let Some(help) = &diag.help {
        let pad = " ".repeat(line_col(src, diag.span.start).0.to_string().len());
        out.push_str(&format!("{pad} = help: {help}\n"));
    }
    if let Some((span, note)) = &diag.note {
        out.push_str(&format!("note: {note}\n"));
        out.push_str(&snippet(*span, path, src));
    }
    out
}

/// The location of a span and its line, with carets under it.
fn snippet(span: Span, path: &str, src: &str) -> String {
    let (line, col) = line_col(src, span.start);
    let line_text = src.lines().nth(line - 1).unwrap_or("");
    let gutter = line.to_string().len();
    let pad = " ".repeat(gutter);

    let line_start = src[..span.start.min(src.len())]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let line_end = line_start + line_text.len();
    let caret_end = span.end.clamp(span.start + 1, line_end.max(span.start + 1));
    let width = src
        .get(span.start..caret_end.min(src.len()))
        .map(|s| s.chars().count())
        .unwrap_or(1)
        .max(1);

    let mut out = String::new();
    out.push_str(&format!("{pad}--> {path}:{line}:{col}\n"));
    out.push_str(&format!("{pad} |\n"));
    out.push_str(&format!("{line} | {line_text}\n"));
    out.push_str(&format!(
        "{pad} | {}{}\n",
        " ".repeat(col - 1),
        "^".repeat(width)
    ));
    out
}

/// Renders a diagnostic whose span is a global offset in `map`.
pub fn render_in(diag: &Diag, map: &crate::source::SourceMap) -> String {
    let file = map.file(diag.span.start);
    let local = |span: Span, base: usize| Span::new(span.start - base, span.end.saturating_sub(base));
    let main = Diag { span: local(diag.span, file.base), note: None, ..diag.clone() };
    let mut out = render(&main, &file.path, &file.src);
    if let Some((span, note)) = &diag.note {
        let other = map.file(span.start);
        out.push_str(&format!("note: {note}\n"));
        out.push_str(&snippet(local(*span, other.base), &other.path, &other.src));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_col_counts_from_one() {
        let src = "fn main() {\n    x\n}";
        assert_eq!(line_col(src, 0), (1, 1));
        assert_eq!(line_col(src, 16), (2, 5));
    }

    #[test]
    fn render_points_at_span() {
        let src = "fn main() {\n    print(x)\n}";
        let diag = Diag::new("undeclared name `x`", Span::new(22, 23));
        let out = render(&diag, "main.lu", src);
        assert!(out.contains("--> main.lu:2:11"));
        assert!(out.contains("2 |     print(x)"));
        assert!(out.contains("  |           ^\n"));
    }
}
