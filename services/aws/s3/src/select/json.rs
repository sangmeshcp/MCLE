//! JSON that keeps the order of an object's members and the text of its numbers, both of which
//! a selected record repeats.

use std::fmt::Write;

/// Deeper than any record worth selecting from; the value is walked recursively.
const MAX_DEPTH: usize = 64;

#[derive(Clone, Debug, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    pub fn write(&self, out: &mut String) {
        match self {
            J::Null => out.push_str("null"),
            J::Bool(b) => {
                let _ = write!(out, "{b}");
            }
            J::Num(n) => out.push_str(n),
            J::Str(s) => quote(s, out),
            J::Arr(items) => {
                out.push('[');
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.write(out);
                }
                out.push(']');
            }
            J::Obj(members) => {
                out.push('{');
                for (i, (k, v)) in members.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    quote(k, out);
                    out.push(':');
                    v.write(out);
                }
                out.push('}');
            }
        }
    }
}

fn quote(s: &str, out: &mut String) {
    out.push_str(&serde_json::Value::String(s.into()).to_string());
}

/// Every top-level value of `text`, whether one per line or one document.
pub fn values(text: &str) -> Result<Vec<J>, String> {
    let mut r = Reader { text, at: 0 };
    let mut out = Vec::new();
    loop {
        r.space();
        if r.at == r.text.len() {
            return Ok(out);
        }
        out.push(r.value(0)?);
    }
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn space(&mut self) {
        while self.peek().is_some_and(|b| b.is_ascii_whitespace()) {
            self.at += 1;
        }
    }

    fn take(&mut self, b: u8) -> bool {
        self.space();
        let found = self.peek() == Some(b);
        self.at += usize::from(found);
        found
    }

    fn bad(&self) -> String {
        format!("invalid JSON at byte {}", self.at)
    }

    fn string(&mut self) -> Result<String, String> {
        let start = self.at;
        self.at += 1;
        while let Some(b) = self.peek() {
            self.at += 1;
            match b {
                b'\\' => self.at += 1,
                b'"' => {
                    return serde_json::from_str(&self.text[start..self.at]).map_err(|_| self.bad())
                }
                _ => {}
            }
        }
        Err(self.bad())
    }

    fn value(&mut self, depth: usize) -> Result<J, String> {
        if depth > MAX_DEPTH {
            return Err("JSON is nested too deeply".into());
        }
        self.space();
        match self.peek() {
            Some(b'"') => self.string().map(J::Str),
            Some(b'[') => {
                self.at += 1;
                let mut items = Vec::new();
                if self.take(b']') {
                    return Ok(J::Arr(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    if self.take(b']') {
                        return Ok(J::Arr(items));
                    }
                    if !self.take(b',') {
                        return Err(self.bad());
                    }
                }
            }
            Some(b'{') => {
                self.at += 1;
                let mut members = Vec::new();
                if self.take(b'}') {
                    return Ok(J::Obj(members));
                }
                loop {
                    self.space();
                    if self.peek() != Some(b'"') {
                        return Err(self.bad());
                    }
                    let k = self.string()?;
                    if !self.take(b':') {
                        return Err(self.bad());
                    }
                    members.push((k, self.value(depth + 1)?));
                    if self.take(b'}') {
                        return Ok(J::Obj(members));
                    }
                    if !self.take(b',') {
                        return Err(self.bad());
                    }
                }
            }
            _ => {
                let rest = &self.text[self.at..];
                let end = rest
                    .find(|c: char| c.is_ascii_whitespace() || ",]}".contains(c))
                    .unwrap_or(rest.len());
                let word = &rest[..end];
                let v = match word {
                    "null" => J::Null,
                    "true" => J::Bool(true),
                    "false" => J::Bool(false),
                    n if serde_json::from_str::<serde_json::Number>(n).is_ok() => J::Num(n.into()),
                    _ => return Err(self.bad()),
                };
                self.at += end;
                Ok(v)
            }
        }
    }
}
