//! Runtime values. Arrays and objects carry their logical size and depth, so sharing cannot build
//! a value too large to print or too deep to drop.

use super::eval::Function;
use super::Error;
use std::rc::Rc;

/// Deepest value an expression may build.
pub const MAX_VALUE_DEPTH: usize = 512;
/// Largest logical size of one value, in units of roughly 16 bytes.
pub const MAX_VALUE_SIZE: u64 = 4_000_000;

#[derive(Clone, Default)]
pub enum Val {
    /// JSONata's "nothing".
    #[default]
    Undef,
    Null,
    Bool(bool),
    Num(f64),
    Str(Rc<str>),
    Arr(Rc<Arr>),
    Obj(Rc<Obj>),
    Func(Rc<Function>),
}

#[derive(Clone, Default)]
pub struct Arr {
    pub items: Vec<Val>,
    /// A query result, which collapses when it has fewer than two items.
    pub seq: bool,
    /// The sequence stays an array even with one item (`a[]`).
    pub keep: bool,
    /// Built by an array constructor, so a path does not flatten it.
    pub cons: bool,
    size: u64,
    depth: usize,
}

pub struct Obj {
    pub entries: Vec<(Rc<str>, Val)>,
    size: u64,
    depth: usize,
}

impl Obj {
    pub fn get(&self, key: &str) -> Option<&Val> {
        self.entries.iter().find(|(k, _)| &**k == key).map(|e| &e.1)
    }
}

fn too_big() -> Error {
    Error::new(
        "U1001",
        "the expression built a value that is too large or too deeply nested",
    )
}

fn measure<'a>(items: impl Iterator<Item = &'a Val>) -> Result<(u64, usize), Error> {
    let (mut size, mut depth) = (1u64, 0);
    for v in items {
        size = size.saturating_add(v.size());
        depth = depth.max(v.depth());
    }
    if size > MAX_VALUE_SIZE || depth >= MAX_VALUE_DEPTH {
        return Err(too_big());
    }
    Ok((size, depth + 1))
}

impl Val {
    pub fn str(s: impl AsRef<str>) -> Val {
        Val::Str(Rc::from(s.as_ref()))
    }

    pub fn size(&self) -> u64 {
        match self {
            Val::Str(s) => 1 + s.len() as u64 / 16,
            Val::Arr(a) => a.size,
            Val::Obj(o) => o.size,
            _ => 1,
        }
    }

    pub fn depth(&self) -> usize {
        match self {
            Val::Arr(a) => a.depth,
            Val::Obj(o) => o.depth,
            Val::Func(f) => f.depth(),
            _ => 0,
        }
    }

    pub fn array(items: Vec<Val>) -> Result<Val, Error> {
        Arr::build(items, false, false, false)
    }

    pub fn seq(items: Vec<Val>) -> Result<Val, Error> {
        Arr::build(items, true, false, false)
    }

    pub fn object(entries: Vec<(Rc<str>, Val)>) -> Result<Val, Error> {
        let (size, depth) = measure(entries.iter().map(|e| &e.1))?;
        let size = entries
            .iter()
            .fold(size, |n, (k, _)| n.saturating_add(k.len() as u64 / 16));
        Ok(Val::Obj(Rc::new(Obj {
            entries,
            size,
            depth,
        })))
    }

    pub fn is_undef(&self) -> bool {
        matches!(self, Val::Undef)
    }

    pub fn is_func(&self) -> bool {
        matches!(self, Val::Func(_))
    }

    pub fn as_num(&self) -> Option<f64> {
        match self {
            Val::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Val::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_arr(&self) -> Option<&Arr> {
        match self {
            Val::Arr(a) => Some(a),
            _ => None,
        }
    }

    /// The items of an array, or the value itself as the only one.
    pub fn items(&self) -> &[Val] {
        match self {
            Val::Undef => &[],
            Val::Arr(a) => &a.items,
            v => std::slice::from_ref(v),
        }
    }

    pub fn from_json(v: &serde_json::Value) -> Result<Val, Error> {
        use serde_json::Value as J;
        Ok(match v {
            J::Null => Val::Null,
            J::Bool(b) => Val::Bool(*b),
            J::Number(n) => Val::Num(n.as_f64().unwrap_or(f64::NAN)),
            J::String(s) => Val::str(s),
            J::Array(a) => Val::array(a.iter().map(Val::from_json).collect::<Result<_, _>>()?)?,
            J::Object(o) => Val::object(
                o.iter()
                    .map(|(k, v)| Ok((Rc::from(k.as_str()), Val::from_json(v)?)))
                    .collect::<Result<_, Error>>()?,
            )?,
        })
    }

    /// `None` for undefined. Functions become empty strings, as in `$string`.
    pub fn to_json(&self) -> Result<Option<serde_json::Value>, Error> {
        use serde_json::Value as J;
        Ok(Some(match self {
            Val::Undef => return Ok(None),
            Val::Null => J::Null,
            Val::Bool(b) => J::Bool(*b),
            Val::Num(n) => number_to_json(*n)?,
            Val::Str(s) => J::String(s.to_string()),
            Val::Func(_) => J::String(String::new()),
            Val::Arr(a) => {
                let mut out = Vec::with_capacity(a.items.len());
                for v in &a.items {
                    out.extend(v.to_json()?);
                }
                J::Array(out)
            }
            Val::Obj(o) => {
                let mut out = serde_json::Map::new();
                for (k, v) in &o.entries {
                    if let Some(v) = v.to_json()? {
                        out.insert(k.to_string(), v);
                    }
                }
                J::Object(out)
            }
        }))
    }
}

fn number_to_json(n: f64) -> Result<serde_json::Value, Error> {
    if !n.is_finite() {
        return Err(Error::new("D1001", "number out of range"));
    }
    // A whole number is written without a fraction, as JavaScript does.
    if n.fract() == 0.0 && n.abs() < 9.0e15 {
        return Ok(serde_json::Value::from(n as i64));
    }
    Ok(serde_json::Number::from_f64(n).map_or(serde_json::Value::Null, serde_json::Value::Number))
}

impl Arr {
    pub fn build(items: Vec<Val>, seq: bool, keep: bool, cons: bool) -> Result<Val, Error> {
        let (size, depth) = measure(items.iter())?;
        Ok(Val::Arr(Rc::new(Arr {
            items,
            seq,
            keep,
            cons,
            size,
            depth,
        })))
    }

    /// The same items with other flags.
    pub fn flagged(&self, seq: bool, keep: bool, cons: bool) -> Val {
        Val::Arr(Rc::new(Arr {
            items: self.items.clone(),
            seq,
            keep,
            cons,
            size: self.size,
            depth: self.depth,
        }))
    }
}

pub fn deep_eq(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Null, Val::Null) => true,
        (Val::Bool(a), Val::Bool(b)) => a == b,
        (Val::Num(a), Val::Num(b)) => a == b,
        (Val::Str(a), Val::Str(b)) => a == b,
        (Val::Arr(a), Val::Arr(b)) => {
            a.items.len() == b.items.len()
                && a.items.iter().zip(&b.items).all(|(a, b)| deep_eq(a, b))
        }
        (Val::Obj(a), Val::Obj(b)) => {
            a.entries.len() == b.entries.len()
                && a.entries
                    .iter()
                    .all(|(k, v)| b.get(k).is_some_and(|w| deep_eq(v, w)))
        }
        (Val::Func(a), Val::Func(b)) => Rc::ptr_eq(a, b),
        _ => false,
    }
}
