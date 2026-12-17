use std::{fmt, rc::Rc};

#[derive(Debug)]
pub(crate) struct Source {
    name: String,
    text: String,
    lines: Vec<usize>,
}

impl Source {
    pub fn new(name: &str, text: &str) -> Rc<Self> {
        let lines = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        Rc::new(Self {
            name: name.into(),
            text: text.into(),
            lines,
        })
    }

    pub fn span(self: &Rc<Self>, start: usize, end: usize) -> Span {
        Span {
            source: self.clone(),
            start,
            end,
        }
    }
}

/// UTF-8 byte offsets, end exclusive. Line and character column are one-based.
#[derive(Clone, Debug)]
pub struct Span {
    source: Rc<Source>,
    start: usize,
    end: usize,
}

impl Span {
    pub fn range(&self) -> std::ops::Range<usize> {
        self.start..self.end
    }
    pub fn name(&self) -> &str {
        &self.source.name
    }
    pub fn location(&self) -> (usize, usize) {
        let line = self.source.lines.partition_point(|&i| i <= self.start);
        let start = self.source.lines[line - 1];
        (
            line,
            self.source.text[start..self.start].chars().count() + 1,
        )
    }
    pub(crate) fn limit(&self, message: &str) -> Error {
        let mut err = self.error(message);
        err.fatal = true;
        err
    }
    pub(crate) fn error(&self, message: impl Into<String>) -> Error {
        Error {
            message: message.into(),
            span: self.clone(),
            incomplete: false,
            fatal: false,
            trace: Vec::new(),
        }
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (line, col) = self.location();
        write!(f, "{}:{line}:{col}", self.name())
    }
}

#[derive(Debug)]
pub struct Error {
    pub message: String,
    pub span: Span,
    pub(crate) incomplete: bool,
    pub(crate) fatal: bool,
    pub(crate) trace: Vec<(Rc<str>, Span)>,
}

impl Error {
    pub fn is_incomplete(&self) -> bool {
        self.incomplete
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = &self.span;
        let (line, _) = s.location();
        let start = s.source.lines[line - 1];
        let snippet = s.source.text[start..].split('\n').next().unwrap_or("");
        let indent: String = s.source.text[start..s.start]
            .chars()
            .map(|c| if c == '\t' { '\t' } else { ' ' })
            .collect();
        let width = s.source.text[s.range()]
            .split('\n')
            .next()
            .unwrap_or("")
            .chars()
            .count()
            .max(1);
        write!(
            f,
            "{s}: {}\n  {snippet}\n  {indent}{}",
            self.message,
            "^".repeat(width)
        )?;
        for (name, at) in &self.trace {
            write!(f, "\n  in {name} at {at}")?;
        }
        Ok(())
    }
}
impl std::error::Error for Error {}
pub(crate) type Result<T> = std::result::Result<T, Error>;
