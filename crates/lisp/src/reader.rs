use crate::{
    Kind, Value,
    source::{Result, Source},
};
use std::rc::Rc;

pub fn read(name: &str, text: &str) -> Result<Vec<Value>> {
    if text.len() > 1024 * 1024 {
        return Err(Source::new(name, "")
            .span(0, 0)
            .error("source exceeds 1 MiB"));
    }
    let mut r = Reader {
        forms: 100_000,
        text,
        pos: 0,
        source: Source::new(name, text),
    };
    let mut forms = Vec::new();
    while r.skip().is_some() {
        forms.push(r.form(0)?);
    }
    Ok(forms)
}

struct Reader<'a> {
    text: &'a str,
    pos: usize,
    forms: usize,
    source: Rc<Source>,
}

impl Reader<'_> {
    fn peek(&self) -> Option<char> {
        self.text[self.pos..].chars().next()
    }
    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }
    fn skip(&mut self) -> Option<char> {
        loop {
            match self.peek()? {
                ';' => while !matches!(self.next(), None | Some('\n')) {},
                c if c.is_whitespace() => {
                    self.next();
                }
                c => return Some(c),
            }
        }
    }
    fn incomplete(&self, start: usize, msg: &str) -> crate::Error {
        let mut err = self.source.span(start, self.pos).error(msg);
        err.incomplete = true;
        err
    }
    fn form(&mut self, depth: usize) -> Result<Value> {
        let start = self.pos;
        self.forms = self
            .forms
            .checked_sub(1)
            .ok_or_else(|| self.source.span(start, start).error("form limit exceeded"))?;
        if depth >= 128 {
            return Err(self
                .source
                .span(start, start)
                .error("reader nesting limit exceeded"));
        }
        let c = self.next().expect("form follows lookahead");
        let kind = match c {
            '(' => {
                let mut xs = Vec::new();
                loop {
                    match self.skip() {
                        Some(')') => {
                            self.next();
                            break;
                        }
                        Some(_) => xs.push(self.form(depth + 1)?),
                        None => return Err(self.incomplete(start, "unclosed list, expected ')'")),
                    }
                }
                Kind::List(xs.into())
            }
            ')' => return Err(self.source.span(start, self.pos).error("unexpected ')'")),
            '"' => Kind::Str(self.string(start)?.into()),
            '\'' | '`' | ',' => {
                let prefix = match c {
                    '\'' => "quote",
                    '`' => "quasiquote",
                    _ if self.peek() == Some('@') => {
                        self.next();
                        "unquote-splicing"
                    }
                    _ => "unquote",
                };
                let head = Value::symbol(prefix).at(self.source.span(start, self.pos));
                if self.skip().is_none() {
                    return Err(self.incomplete(start, "expected form after prefix"));
                }
                Kind::List(vec![head, self.form(depth + 1)?].into())
            }
            _ => {
                while self
                    .peek()
                    .is_some_and(|c| !c.is_whitespace() && !"();'`\", ".contains(c))
                {
                    self.next();
                }
                let word = &self.text[start..self.pos];
                let digits = word.strip_prefix(['-', '+']).unwrap_or(word);
                match word {
                    "nil" => Kind::Nil,
                    "true" => Kind::Bool(true),
                    "false" => Kind::Bool(false),
                    _ if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
                        Kind::Int(word.parse().map_err(|_| {
                            self.source
                                .span(start, self.pos)
                                .error("integer outside i64 range")
                        })?)
                    }
                    _ => Kind::Symbol(word.into()),
                }
            }
        };
        let span = self.source.span(start, self.pos);
        Ok(Value::new(kind).checked(&span)?.at(span))
    }
    fn string(&mut self, start: usize) -> Result<String> {
        let mut out = String::new();
        while let Some(c) = self.next() {
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let escape = self.pos - 1;
                    out.push(match self.next() {
                        Some('n') => '\n',
                        Some('t') => '\t',
                        Some('r') => '\r',
                        Some(c @ ('"' | '\\')) => c,
                        None => break,
                        _ => {
                            return Err(self
                                .source
                                .span(escape, self.pos)
                                .error("unknown string escape"));
                        }
                    });
                }
                _ => out.push(c),
            }
        }
        Err(self.incomplete(start, "unclosed string"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_and_prefix_spans() {
        let values = read("test", "; ignore\n λ '猫").unwrap();
        let s = values[1].span().unwrap();
        assert_eq!(s.location(), (2, 4));
        assert_eq!(s.range(), 13..17);
        assert_eq!(values[1].to_string(), "(quote 猫)");
    }
    #[test]
    fn incomplete_vs_invalid() {
        for text in ["(", "' ; comment", "\"abc"] {
            assert!(read("test", text).unwrap_err().is_incomplete());
        }
        for text in [")", "\"\\x\"", "9223372036854775808"] {
            assert!(!read("test", text).unwrap_err().is_incomplete());
        }
    }
}
