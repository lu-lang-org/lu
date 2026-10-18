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
}

impl Diag {
    pub fn new(message: impl Into<String>, span: Span) -> Diag {
        Diag { message: message.into(), span, help: None }
    }

    pub fn with_help(mut self, help: impl Into<String>) -> Diag {
        self.help = Some(help.into());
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
    let (line, col) = line_col(src, diag.span.start);
    let line_text = src.lines().nth(line - 1).unwrap_or("");
    let gutter = line.to_string().len();
    let pad = " ".repeat(gutter);

    let line_start = src[..diag.span.start.min(src.len())]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let line_end = line_start + line_text.len();
    let caret_end = diag.span.end.clamp(diag.span.start + 1, line_end.max(diag.span.start + 1));
    let width = src
        .get(diag.span.start..caret_end.min(src.len()))
        .map(|s| s.chars().count())
        .unwrap_or(1)
        .max(1);

    let mut out = String::new();
    out.push_str(&format!("error: {}\n", diag.message));
    out.push_str(&format!("{pad}--> {path}:{line}:{col}\n"));
    out.push_str(&format!("{pad} |\n"));
    out.push_str(&format!("{line} | {line_text}\n"));
    out.push_str(&format!(
        "{pad} | {}{}\n",
        " ".repeat(col - 1),
        "^".repeat(width)
    ));
    if let Some(help) = &diag.help {
        out.push_str(&format!("{pad} = help: {help}\n"));
    }
    out
}

/// Renders a diagnostic whose span is a global offset in `map`.
pub fn render_in(diag: &Diag, map: &crate::source::SourceMap) -> String {
    let file = map.file(diag.span.start);
    let local = Diag {
        message: diag.message.clone(),
        span: Span::new(diag.span.start - file.base, diag.span.end.saturating_sub(file.base)),
        help: diag.help.clone(),
    };
    render(&local, &file.path, &file.src)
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
