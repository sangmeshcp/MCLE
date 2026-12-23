//! The JSONPath subset Step Functions documents: child and index access, wildcards, slices,
//! unions, recursive descent and `[?(…)]` filters.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum Segment {
    Child(String),
    Index(i64),
    Wildcard,
    Slice(Option<i64>, Option<i64>, i64),
    Union(Vec<Segment>),
    Descend,
    Filter(Box<Filter>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    /// A path relative to the element (`@`) or the document (`$`).
    Path(bool, Vec<Segment>),
    Literal(Value),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Filter {
    And(Box<Filter>, Box<Filter>),
    Or(Box<Filter>, Box<Filter>),
    Not(Box<Filter>),
    Exists(Operand),
    Compare(Operand, &'static str, Operand),
}

/// A parsed path. `variable` is the name after `$` in `$name.field`.
#[derive(Debug, Clone, PartialEq)]
pub struct Path {
    pub variable: Option<String>,
    /// Written `$$.…`: the context object.
    pub context: bool,
    pub segments: Vec<Segment>,
}

const MAX_SEGMENTS: usize = 100;

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    depth: u8,
}

type Result<T> = std::result::Result<T, String>;

pub fn parse(text: &str) -> Result<Path> {
    let mut p = Parser {
        s: text.as_bytes(),
        i: 0,
        depth: 0,
    };
    if !p.eat(b'$') {
        return Err(format!("path {text:?} must start with '$'"));
    }
    let context = p.eat(b'$');
    let variable = (!context).then(|| p.name()).flatten().map(str::to_string);
    let segments = p.segments()?;
    if p.i != p.s.len() {
        return Err(format!("invalid path {text:?}"));
    }
    Ok(Path {
        variable,
        context,
        segments,
    })
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }
    fn eat(&mut self, c: u8) -> bool {
        let hit = self.peek() == Some(c);
        self.i += usize::from(hit);
        hit
    }
    fn space(&mut self) {
        while self.peek() == Some(b' ') {
            self.i += 1;
        }
    }
    fn name(&mut self) -> Option<&'a str> {
        let start = self.i;
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-' || c >= 0x80)
        {
            self.i += 1;
        }
        (self.i > start)
            .then(|| std::str::from_utf8(&self.s[start..self.i]).ok())
            .flatten()
    }

    fn segments(&mut self) -> Result<Vec<Segment>> {
        let mut out = Vec::new();
        loop {
            // A ResultPath nests one level per segment, and matching recurses once per segment.
            if out.len() > MAX_SEGMENTS {
                return Err("the path has too many segments".into());
            }
            match self.peek() {
                Some(b'.') => {
                    self.i += 1;
                    if self.eat(b'.') {
                        out.push(Segment::Descend);
                        if self.peek() == Some(b'[') {
                            continue;
                        }
                    }
                    if self.eat(b'*') {
                        out.push(Segment::Wildcard);
                    } else {
                        let n = self.name().ok_or("expected a name after '.'")?;
                        out.push(Segment::Child(n.to_string()));
                    }
                }
                Some(b'[') => {
                    self.i += 1;
                    out.push(self.bracket()?);
                }
                _ => return Ok(out),
            }
        }
    }

    fn bracket(&mut self) -> Result<Segment> {
        self.space();
        if self.eat(b'?') {
            if !self.eat(b'(') {
                return Err("expected '(' after '?'".into());
            }
            let f = self.or()?;
            self.space();
            if !(self.eat(b')') && self.eat(b']')) {
                return Err("unterminated filter".into());
            }
            return Ok(Segment::Filter(Box::new(f)));
        }
        let mut items = Vec::new();
        loop {
            self.space();
            let item = match self.peek() {
                Some(b'*') => {
                    self.i += 1;
                    Segment::Wildcard
                }
                Some(q @ (b'\'' | b'"')) => Segment::Child(self.quoted(q)?),
                _ => {
                    let first = self.int();
                    if self.eat(b':') {
                        let end = self.int();
                        let step = if self.eat(b':') {
                            self.int().unwrap_or(1)
                        } else {
                            1
                        };
                        if step <= 0 {
                            return Err("slice step must be positive".into());
                        }
                        Segment::Slice(first, end, step)
                    } else {
                        Segment::Index(first.ok_or("expected an index")?)
                    }
                }
            };
            items.push(item);
            self.space();
            if self.eat(b']') {
                break;
            }
            if !self.eat(b',') {
                return Err("expected ']'".into());
            }
        }
        Ok(match items.len() {
            1 => items.remove(0),
            _ => Segment::Union(items),
        })
    }

    fn int(&mut self) -> Option<i64> {
        self.space();
        let start = self.i;
        self.eat(b'-');
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[start..self.i])
            .ok()?
            .parse()
            .ok()
    }

    fn quoted(&mut self, q: u8) -> Result<String> {
        self.i += 1;
        let mut out = Vec::new();
        while let Some(c) = self.peek() {
            self.i += 1;
            match c {
                b'\\' => {
                    out.push(self.peek().ok_or("unterminated string")?);
                    self.i += 1;
                }
                c if c == q => return Ok(String::from_utf8_lossy(&out).into_owned()),
                c => out.push(c),
            }
        }
        Err("unterminated string".into())
    }

    fn or(&mut self) -> Result<Filter> {
        let mut f = self.and()?;
        loop {
            self.space();
            if self.s[self.i..].starts_with(b"||") {
                self.i += 2;
                f = Filter::Or(Box::new(f), Box::new(self.and()?));
            } else {
                return Ok(f);
            }
        }
    }

    fn and(&mut self) -> Result<Filter> {
        let mut f = self.term()?;
        loop {
            self.space();
            if self.s[self.i..].starts_with(b"&&") {
                self.i += 2;
                f = Filter::And(Box::new(f), Box::new(self.term()?));
            } else {
                return Ok(f);
            }
        }
    }

    fn term(&mut self) -> Result<Filter> {
        self.depth += 1;
        if self.depth > 32 {
            return Err("filter is nested too deeply".into());
        }
        self.space();
        if self.eat(b'!') {
            return Ok(Filter::Not(Box::new(self.term()?)));
        }
        if self.eat(b'(') {
            let f = self.or()?;
            self.space();
            if !self.eat(b')') {
                return Err("expected ')'".into());
            }
            return Ok(f);
        }
        let left = self.operand()?;
        self.space();
        for op in ["==", "!=", "<=", ">=", "<", ">"] {
            if self.s[self.i..].starts_with(op.as_bytes()) {
                self.i += op.len();
                let right = self.operand()?;
                return Ok(Filter::Compare(left, op, right));
            }
        }
        Ok(Filter::Exists(left))
    }

    fn operand(&mut self) -> Result<Operand> {
        self.space();
        match self.peek() {
            Some(c @ (b'@' | b'$')) => {
                self.i += 1;
                Ok(Operand::Path(c == b'@', self.segments()?))
            }
            Some(q @ (b'\'' | b'"')) => Ok(Operand::Literal(Value::String(self.quoted(q)?))),
            _ => {
                let start = self.i;
                while self
                    .peek()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c))
                {
                    self.i += 1;
                }
                serde_json::from_slice(&self.s[start..self.i])
                    .map(Operand::Literal)
                    .map_err(|_| "expected a value in a filter".into())
            }
        }
    }
}

impl Path {
    /// Whether the path names at most one value.
    pub fn definite(&self) -> bool {
        self.segments
            .iter()
            .all(|s| matches!(s, Segment::Child(_) | Segment::Index(_)))
    }

    /// The value at the path in `root`: the value itself for a definite path (`None` when it is
    /// absent), else the array of matches.
    pub fn read(&self, root: &Value) -> Option<Value> {
        if self.definite() {
            let mut at = root;
            for s in &self.segments {
                at = step(at, s)?;
            }
            return Some(at.clone());
        }
        let mut budget = 100_000;
        let hits = select(root, root, &self.segments, &mut budget)?;
        Some(Value::Array(hits.into_iter().cloned().collect()))
    }
}

fn index(len: usize, i: i64) -> Option<usize> {
    let i = if i < 0 { i + len as i64 } else { i };
    usize::try_from(i).ok().filter(|i| *i < len)
}

fn step<'a>(at: &'a Value, s: &Segment) -> Option<&'a Value> {
    match s {
        Segment::Child(k) => at.as_object()?.get(k),
        Segment::Index(i) => {
            let a = at.as_array()?;
            a.get(index(a.len(), *i)?)
        }
        _ => None,
    }
}

fn children(v: &Value) -> Vec<&Value> {
    match v {
        Value::Array(a) => a.iter().collect(),
        Value::Object(o) => o.values().collect(),
        _ => Vec::new(),
    }
}

/// `None` when the path matches more than the budget allows.
fn select<'a>(
    root: &'a Value,
    at: &'a Value,
    segments: &[Segment],
    budget: &mut usize,
) -> Option<Vec<&'a Value>> {
    *budget = budget.checked_sub(1)?;
    let Some((s, rest)) = segments.split_first() else {
        return Some(vec![at]);
    };
    let next: Vec<&Value> = match s {
        Segment::Child(_) | Segment::Index(_) => step(at, s).into_iter().collect(),
        Segment::Wildcard => children(at),
        Segment::Slice(from, to, stride) => {
            let a = at.as_array().map(Vec::as_slice).unwrap_or_default();
            let len = a.len() as i64;
            let clamp = |v: i64| (if v < 0 { v + len } else { v }).clamp(0, len) as usize;
            let (from, to) = (clamp(from.unwrap_or(0)), clamp(to.unwrap_or(len)));
            a.get(from..to.max(from))
                .unwrap_or_default()
                .iter()
                .step_by(*stride as usize)
                .collect()
        }
        Segment::Union(items) => {
            let mut out = Vec::new();
            for i in items {
                out.extend(select(root, at, std::slice::from_ref(i), budget)?);
            }
            out
        }
        Segment::Descend => {
            // The node itself, then every descendant.
            let mut out = select(root, at, rest, budget)?;
            for c in children(at) {
                out.extend(select(root, c, segments, budget)?);
            }
            return Some(out);
        }
        Segment::Filter(f) => children(at)
            .into_iter()
            .filter(|c| holds(f, root, c))
            .collect(),
    };
    let mut out = Vec::new();
    for n in next {
        out.extend(select(root, n, rest, budget)?);
    }
    Some(out)
}

fn operand(o: &Operand, root: &Value, at: &Value) -> Option<Value> {
    match o {
        Operand::Literal(v) => Some(v.clone()),
        Operand::Path(relative, segments) => Path {
            variable: None,
            context: false,
            segments: segments.clone(),
        }
        .read(if *relative { at } else { root }),
    }
}

fn holds(f: &Filter, root: &Value, at: &Value) -> bool {
    match f {
        Filter::And(a, b) => holds(a, root, at) && holds(b, root, at),
        Filter::Or(a, b) => holds(a, root, at) || holds(b, root, at),
        Filter::Not(a) => !holds(a, root, at),
        Filter::Exists(o) => operand(o, root, at).is_some(),
        Filter::Compare(a, op, b) => {
            let (Some(a), Some(b)) = (operand(a, root, at), operand(b, root, at)) else {
                return false;
            };
            let order = match (&a, &b) {
                (Value::Number(a), Value::Number(b)) => a.as_f64().partial_cmp(&b.as_f64()),
                (Value::String(a), Value::String(b)) => Some(a.cmp(b)),
                _ => (a == b).then_some(std::cmp::Ordering::Equal),
            };
            match *op {
                "==" => order.is_some_and(|o| o.is_eq()),
                "!=" => !order.is_some_and(|o| o.is_eq()),
                "<" => order.is_some_and(|o| o.is_lt()),
                "<=" => order.is_some_and(|o| o.is_le()),
                ">" => order.is_some_and(|o| o.is_gt()),
                _ => order.is_some_and(|o| o.is_ge()),
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(p: &str, v: &Value) -> Option<Value> {
        parse(p).unwrap().read(v)
    }

    #[test]
    fn long_paths_are_refused() {
        assert!(parse(&format!("${}", ".a".repeat(100_000))).is_err());
        assert!(parse(&format!("$[?(@{}==1)]", ".a".repeat(100_000))).is_err());
        assert!(parse(&format!("$[?({}@.a)]", "!".repeat(100_000))).is_err());
        assert!(parse(&format!("$[?({}@.a)]", "(".repeat(100_000))).is_err());
        assert!(parse(&format!("${}", ".a".repeat(100))).is_ok());
    }

    #[test]
    fn paths() {
        let v = json!({"a": {"b": [1, 2, 3, 4]}, "x y": 5,
            "items": [{"p": 5, "n": "a"}, {"p": 20, "n": "b"}]});
        assert_eq!(read("$", &v), Some(v.clone()));
        assert_eq!(read("$.a.b[0]", &v), Some(json!(1)));
        assert_eq!(read("$.a.b[-1]", &v), Some(json!(4)));
        assert_eq!(read("$['x y']", &v), Some(json!(5)));
        assert_eq!(read("$.a.b[1:3]", &v), Some(json!([2, 3])));
        assert_eq!(read("$.a.b[-2:]", &v), Some(json!([3, 4])));
        assert_eq!(read("$.a.b[0,2]", &v), Some(json!([1, 3])));
        assert_eq!(read("$.items[*].n", &v), Some(json!(["a", "b"])));
        assert_eq!(read("$..n", &v), Some(json!(["a", "b"])));
        assert_eq!(read("$.items[?(@.p > 10)].n", &v), Some(json!(["b"])));
        assert_eq!(read("$.missing", &v), None);
        assert_eq!(read("$.a.b[9]", &v), None);
        assert_eq!(read("$.items[?(@.p > 99)]", &v), Some(json!([])));
        assert!(parse("$$.Task.Token").unwrap().context);
        assert_eq!(parse("$v.a").unwrap().variable.as_deref(), Some("v"));
        assert!(parse("a.b").is_err());
        assert!(parse("$.a[").is_err());
    }
}
