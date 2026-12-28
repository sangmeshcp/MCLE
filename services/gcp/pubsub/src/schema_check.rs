//! Validation of message data against Avro and Protocol Buffers schema definitions, in the
//! JSON and binary encodings Pub/Sub offers.

use base64::Engine as _;
use serde_json::Value;
use std::collections::HashMap;

/// Recursion allowed while walking a value; schemas may refer to themselves.
const DEPTH: usize = 64;

pub(crate) enum Definition {
    Avro(Avro),
    Proto(Proto),
}

pub(crate) fn parse(kind: &str, text: &str) -> Result<Definition, String> {
    match kind {
        "AVRO" => Avro::parse(text).map(Definition::Avro),
        "PROTOCOL_BUFFER" => Proto::parse(text).map(Definition::Proto),
        _ => Err("Schema type must be AVRO or PROTOCOL_BUFFER.".into()),
    }
}

impl Definition {
    pub(crate) fn check(&self, encoding: &str, data: &[u8]) -> Result<(), String> {
        match encoding {
            "JSON" => {
                let v: Value = serde_json::from_slice(data).map_err(|e| e.to_string())?;
                match self {
                    Definition::Avro(a) => a.json(&a.root, &v, 0),
                    Definition::Proto(p) => p.json(&p.root, &v, 0),
                }
            }
            "BINARY" => match self {
                Definition::Avro(a) => {
                    let mut rest = data;
                    a.binary(&a.root, &mut rest, 0)?;
                    rest.is_empty()
                        .then_some(())
                        .ok_or_else(|| "trailing bytes".into())
                }
                Definition::Proto(p) => p.binary(&p.root, data, 0),
            },
            _ => Err("Encoding must be JSON or BINARY.".into()),
        }
    }
}

pub(crate) enum Type {
    Primitive(String),
    Named(String),
    Record(Vec<(String, Type, bool)>),
    Enum(Vec<String>),
    Array(Box<Type>),
    Map(Box<Type>),
    Union(Vec<Type>),
    Fixed(usize),
}

pub(crate) struct Avro {
    root: Type,
    names: HashMap<String, Type>,
}

const PRIMITIVES: [&str; 8] = [
    "null", "boolean", "int", "long", "float", "double", "bytes", "string",
];

impl Avro {
    fn parse(text: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
        let mut names = HashMap::new();
        let root = Self::ty(&v, &mut names, 0)?;
        Ok(Avro { root, names })
    }

    fn ty(v: &Value, names: &mut HashMap<String, Type>, depth: usize) -> Result<Type, String> {
        if depth > DEPTH {
            return Err("schema nests too deeply".into());
        }
        match v {
            Value::String(s) if PRIMITIVES.contains(&s.as_str()) => Ok(Type::Primitive(s.clone())),
            Value::String(s) if names.contains_key(s) => Ok(Type::Named(s.clone())),
            Value::String(s) => Err(format!("unknown type {s:?}")),
            Value::Array(a) => {
                let mut out = Vec::new();
                for t in a {
                    out.push(Self::ty(t, names, depth + 1)?);
                }
                Ok(Type::Union(out))
            }
            Value::Object(o) => {
                let kind = o.get("type").ok_or("a type is missing \"type\"")?;
                let Some(kind) = kind.as_str() else {
                    return Self::ty(kind, names, depth + 1);
                };
                let named = |names: &mut HashMap<String, Type>| -> Result<String, String> {
                    let name = o
                        .get("name")
                        .and_then(Value::as_str)
                        .ok_or_else(|| format!("{kind} needs a name"))?;
                    // Claimed before the body is read, so that it can refer to itself.
                    names.insert(name.to_string(), Type::Primitive("null".into()));
                    Ok(name.to_string())
                };
                match kind {
                    "record" | "error" => {
                        let name = named(names)?;
                        let mut fields = Vec::new();
                        for f in o
                            .get("fields")
                            .and_then(Value::as_array)
                            .ok_or("record needs fields")?
                        {
                            let n = f["name"].as_str().ok_or("field needs a name")?;
                            let t = Self::ty(&f["type"], names, depth + 1)?;
                            fields.push((n.to_string(), t, f.get("default").is_some()));
                        }
                        names.insert(name.clone(), Type::Record(fields));
                        Ok(Type::Named(name))
                    }
                    "enum" => {
                        let name = named(names)?;
                        let symbols = o
                            .get("symbols")
                            .and_then(Value::as_array)
                            .ok_or("enum needs symbols")?
                            .iter()
                            .filter_map(|s| s.as_str().map(str::to_string))
                            .collect();
                        names.insert(name.clone(), Type::Enum(symbols));
                        Ok(Type::Named(name))
                    }
                    "fixed" => {
                        let name = named(names)?;
                        let size = o
                            .get("size")
                            .and_then(Value::as_u64)
                            .ok_or("fixed needs a size")?;
                        names.insert(name.clone(), Type::Fixed(size as usize));
                        Ok(Type::Named(name))
                    }
                    "array" => Ok(Type::Array(Box::new(Self::ty(
                        o.get("items").ok_or("array needs items")?,
                        names,
                        depth + 1,
                    )?))),
                    "map" => Ok(Type::Map(Box::new(Self::ty(
                        o.get("values").ok_or("map needs values")?,
                        names,
                        depth + 1,
                    )?))),
                    _ => Self::ty(&Value::String(kind.into()), names, depth + 1),
                }
            }
            _ => Err("not a type".into()),
        }
    }

    fn resolve<'a>(&'a self, t: &'a Type) -> Result<&'a Type, String> {
        match t {
            Type::Named(n) => self.names.get(n).ok_or_else(|| format!("unknown type {n}")),
            t => Ok(t),
        }
    }

    fn branch_name(t: &Type) -> &str {
        match t {
            Type::Primitive(n) | Type::Named(n) => n,
            Type::Array(_) => "array",
            Type::Map(_) => "map",
            _ => "",
        }
    }

    fn json(&self, t: &Type, v: &Value, depth: usize) -> Result<(), String> {
        if depth > DEPTH {
            return Err("value nests too deeply".into());
        }
        let ok = |b: bool, what: &str| b.then_some(()).ok_or_else(|| format!("expected {what}"));
        match self.resolve(t)? {
            Type::Primitive(p) => match p.as_str() {
                "null" => ok(v.is_null(), "null"),
                "boolean" => ok(v.is_boolean(), "a boolean"),
                "int" => ok(
                    v.as_i64().is_some_and(|n| i32::try_from(n).is_ok()),
                    "an int",
                ),
                "long" => ok(v.is_i64(), "a long"),
                "float" | "double" => ok(v.is_number(), "a number"),
                _ => ok(v.is_string(), "a string"),
            },
            Type::Record(fields) => {
                let o = v.as_object().ok_or("expected a record")?;
                if let Some(k) = o.keys().find(|k| !fields.iter().any(|f| &f.0 == *k)) {
                    return Err(format!("unknown field {k}"));
                }
                for (name, t, defaulted) in fields {
                    match o.get(name) {
                        Some(v) => self.json(t, v, depth + 1)?,
                        None if *defaulted => {}
                        None => return Err(format!("missing field {name}")),
                    }
                }
                Ok(())
            }
            Type::Enum(symbols) => ok(
                v.as_str().is_some_and(|s| symbols.iter().any(|x| x == s)),
                "an enum symbol",
            ),
            Type::Array(items) => {
                for v in v.as_array().ok_or("expected an array")? {
                    self.json(items, v, depth + 1)?;
                }
                Ok(())
            }
            Type::Map(values) => {
                for v in v.as_object().ok_or("expected a map")?.values() {
                    self.json(values, v, depth + 1)?;
                }
                Ok(())
            }
            Type::Union(branches) => {
                if v.is_null() {
                    return ok(
                        branches
                            .iter()
                            .any(|b| matches!(b, Type::Primitive(p) if p == "null")),
                        "a non-null value",
                    );
                }
                let (name, value) = v
                    .as_object()
                    .filter(|o| o.len() == 1)
                    .and_then(|o| o.iter().next())
                    .ok_or("a union value is {\"<type>\": value}")?;
                let branch = branches
                    .iter()
                    .find(|b| Self::branch_name(b) == name)
                    .ok_or_else(|| format!("{name} is not a branch of the union"))?;
                self.json(branch, value, depth + 1)
            }
            Type::Fixed(size) => ok(
                v.as_str().is_some_and(|s| s.chars().count() == *size),
                "a fixed",
            ),
            Type::Named(_) => Err("unresolved type".into()),
        }
    }

    fn binary(&self, t: &Type, data: &mut &[u8], depth: usize) -> Result<(), String> {
        if depth > DEPTH {
            return Err("value nests too deeply".into());
        }
        match self.resolve(t)? {
            Type::Primitive(p) => match p.as_str() {
                "null" => Ok(()),
                "boolean" => match take(data, 1)?[0] {
                    0 | 1 => Ok(()),
                    _ => Err("not a boolean".into()),
                },
                "int" | "long" => varint(data).map(drop),
                "float" => take(data, 4).map(drop),
                "double" => take(data, 8).map(drop),
                p => {
                    let n = length(data)?;
                    let bytes = take(data, n)?;
                    if p == "string" {
                        std::str::from_utf8(bytes).map_err(|_| "string is not UTF-8")?;
                    }
                    Ok(())
                }
            },
            Type::Record(fields) => {
                for (_, t, _) in fields {
                    self.binary(t, data, depth + 1)?;
                }
                Ok(())
            }
            Type::Enum(symbols) => {
                let i = length(data)?;
                (i < symbols.len())
                    .then_some(())
                    .ok_or_else(|| "enum index out of range".into())
            }
            t @ (Type::Array(item) | Type::Map(item)) => loop {
                let raw = zigzag(varint(data)?);
                if raw == 0 {
                    return Ok(());
                }
                if raw < 0 {
                    // A negative count is followed by the block's size in bytes.
                    varint(data)?;
                }
                let count = raw.unsigned_abs();
                if count > data.len() as u64 + 1 {
                    return Err("block is longer than the data".into());
                }
                for _ in 0..count {
                    if matches!(t, Type::Map(_)) {
                        let n = length(data)?;
                        take(data, n)?;
                    }
                    self.binary(item, data, depth + 1)?;
                }
            },
            Type::Union(branches) => {
                let i = length(data)?;
                let branch = branches.get(i).ok_or("union index out of range")?;
                self.binary(branch, data, depth + 1)
            }
            Type::Fixed(size) => take(data, *size).map(drop),
            Type::Named(_) => Err("unresolved type".into()),
        }
    }
}

fn take<'a>(data: &mut &'a [u8], n: usize) -> Result<&'a [u8], String> {
    if data.len() < n {
        return Err("data ends early".into());
    }
    let (head, tail) = data.split_at(n);
    *data = tail;
    Ok(head)
}

fn varint(data: &mut &[u8]) -> Result<u64, String> {
    let mut out = 0u64;
    for shift in (0..64).step_by(7) {
        let b = take(data, 1)?[0];
        out |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok(out);
        }
    }
    Err("varint is too long".into())
}

fn zigzag(n: u64) -> i64 {
    (n >> 1) as i64 ^ -((n & 1) as i64)
}

/// A non-negative Avro `long`: a length or an index.
fn length(data: &mut &[u8]) -> Result<usize, String> {
    usize::try_from(zigzag(varint(data)?)).map_err(|_| "negative length".into())
}

#[derive(Clone)]
struct Field {
    name: String,
    number: u64,
    /// A scalar type name, or the full name of a message or enum.
    ty: String,
    repeated: bool,
    required: bool,
    /// Key type of a `map<key, value>`; `ty` is then the value type.
    map_key: Option<String>,
}

pub(crate) struct Proto {
    root: String,
    messages: HashMap<String, Vec<Field>>,
    enums: HashMap<String, Vec<(String, i64)>>,
}

const SCALARS: [&str; 15] = [
    "double", "float", "int32", "int64", "uint32", "uint64", "sint32", "sint64", "fixed32",
    "fixed64", "sfixed32", "sfixed64", "bool", "string", "bytes",
];

fn tokens(text: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        if c == '/' && chars.peek() == Some(&'/') {
            for c in chars.by_ref() {
                if c == '\n' {
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut last = ' ';
            for c in chars.by_ref() {
                if last == '*' && c == '/' {
                    break;
                }
                last = c;
            }
        } else if c == '"' || c == '\'' {
            let mut s = String::from("\"");
            loop {
                match chars.next() {
                    Some('\\') => s.extend(chars.next()),
                    Some(x) if x == c => break,
                    Some(x) => s.push(x),
                    None => return Err("unterminated string".into()),
                }
            }
            out.push(s);
        } else if c.is_alphanumeric() || c == '_' || c == '.' || c == '-' {
            let mut s = c.to_string();
            while let Some(&n) = chars.peek() {
                if !(n.is_alphanumeric() || n == '_' || n == '.' || n == '-') {
                    break;
                }
                s.push(n);
                chars.next();
            }
            out.push(s);
        } else {
            out.push(c.to_string());
        }
    }
    Ok(out)
}

struct Parser {
    tokens: Vec<String>,
    at: usize,
    proto3: bool,
    messages: HashMap<String, Vec<Field>>,
    enums: HashMap<String, Vec<(String, i64)>>,
}

impl Parser {
    fn next(&mut self) -> Result<String, String> {
        let t = self
            .tokens
            .get(self.at)
            .cloned()
            .ok_or("definition ends early")?;
        self.at += 1;
        Ok(t)
    }

    fn peek(&self) -> Option<&str> {
        self.tokens.get(self.at).map(String::as_str)
    }

    fn expect(&mut self, t: &str) -> Result<(), String> {
        let got = self.next()?;
        (got == t)
            .then_some(())
            .ok_or_else(|| format!("expected {t:?}, found {got:?}"))
    }

    /// Skips to the end of the statement, over any bracketed options.
    fn skip(&mut self) -> Result<(), String> {
        let mut depth = 0i32;
        loop {
            match self.next()?.as_str() {
                "{" | "[" => depth += 1,
                "}" | "]" => depth -= 1,
                ";" if depth <= 0 => return Ok(()),
                _ => {}
            }
        }
    }

    fn enumeration(&mut self, scope: &str) -> Result<(), String> {
        let name = format!("{scope}.{}", self.next()?);
        self.expect("{")?;
        let mut values = Vec::new();
        loop {
            match self.next()?.as_str() {
                "}" => break,
                ";" => {}
                "option" | "reserved" => self.skip()?,
                value => {
                    let value = value.to_string();
                    self.expect("=")?;
                    let n = self.next()?;
                    values.push((value, n.parse().map_err(|_| "bad enum number")?));
                    self.skip()?;
                }
            }
        }
        self.enums.insert(name, values);
        Ok(())
    }

    fn message(&mut self, scope: &str, depth: usize) -> Result<String, String> {
        if depth > DEPTH {
            return Err("definition nests too deeply".into());
        }
        let name = format!("{scope}.{}", self.next()?);
        self.expect("{")?;
        let mut fields: Vec<Field> = Vec::new();
        let mut oneof = 0;
        loop {
            let t = self.next()?;
            match t.as_str() {
                "}" if oneof > 0 => oneof -= 1,
                "}" => break,
                ";" => {}
                "option" | "reserved" | "extensions" => self.skip()?,
                "message" => {
                    self.message(&name, depth + 1)?;
                }
                "enum" => self.enumeration(&name)?,
                "oneof" => {
                    self.next()?;
                    self.expect("{")?;
                    oneof += 1;
                }
                "extend" | "group" => return Err(format!("{t} is not supported")),
                _ => {
                    let (mut repeated, mut required) = (false, false);
                    let mut ty = t.clone();
                    if matches!(t.as_str(), "repeated" | "optional" | "required") {
                        repeated = t == "repeated";
                        required = t == "required";
                        ty = self.next()?;
                    } else if !self.proto3 && oneof == 0 && t != "map" {
                        return Err(format!("proto2 field {t:?} needs a label"));
                    }
                    let mut map_key = None;
                    if ty == "map" {
                        self.expect("<")?;
                        map_key = Some(self.next()?);
                        self.expect(",")?;
                        ty = self.next()?;
                        self.expect(">")?;
                    }
                    let field = self.next()?;
                    self.expect("=")?;
                    let number = self
                        .next()?
                        .parse()
                        .map_err(|_| format!("bad number for {field}"))?;
                    self.skip()?;
                    if fields.iter().any(|f| f.number == number || f.name == field) {
                        return Err(format!("field {field} repeats a name or number"));
                    }
                    fields.push(Field {
                        name: field,
                        number,
                        ty,
                        repeated,
                        required,
                        map_key,
                    });
                }
            }
        }
        self.messages.insert(name.clone(), fields);
        Ok(name)
    }
}

impl Proto {
    fn parse(text: &str) -> Result<Self, String> {
        let mut p = Parser {
            tokens: tokens(text)?,
            at: 0,
            proto3: false,
            messages: HashMap::new(),
            enums: HashMap::new(),
        };
        let mut roots = Vec::new();
        while p.peek().is_some() {
            match p.next()?.as_str() {
                "syntax" => {
                    p.expect("=")?;
                    p.proto3 = p.next()? == "\"proto3";
                    p.expect(";")?;
                }
                "package" | "option" => p.skip()?,
                ";" => {}
                "message" => roots.push(p.message("", 0)?),
                "enum" => p.enumeration("")?,
                "import" => return Err("imports are not allowed in a schema".into()),
                t => return Err(format!("unexpected {t:?}")),
            }
        }
        let [root] = roots.as_slice() else {
            return Err("a schema must define exactly one top-level message".into());
        };
        let root = root.clone();
        // Type names resolve from the innermost scope outwards.
        let messages = p.messages.clone();
        for (scope, fields) in &mut p.messages {
            for f in fields {
                if SCALARS.contains(&f.ty.as_str()) {
                    continue;
                }
                let mut at = scope.as_str();
                f.ty = loop {
                    let full = format!("{at}.{}", f.ty.trim_start_matches('.'));
                    if messages.contains_key(&full) || p.enums.contains_key(&full) {
                        break full;
                    }
                    match at.rsplit_once('.') {
                        Some((up, _)) => at = up,
                        None => return Err(format!("unknown type {}", f.ty)),
                    }
                };
            }
        }
        Ok(Proto {
            root,
            messages: p.messages,
            enums: p.enums,
        })
    }

    fn json(&self, message: &str, v: &Value, depth: usize) -> Result<(), String> {
        if depth > DEPTH {
            return Err("value nests too deeply".into());
        }
        let fields = &self.messages[message];
        let o = v.as_object().ok_or("expected an object")?;
        for (k, v) in o {
            let f = fields
                .iter()
                .find(|f| &f.name == k || &camel(&f.name) == k)
                .ok_or_else(|| format!("unknown field {k}"))?;
            if v.is_null() {
                continue;
            }
            if f.map_key.is_some() {
                for v in v.as_object().ok_or("expected a map")?.values() {
                    self.json_value(&f.ty, v, depth)?;
                }
            } else if f.repeated {
                for v in v.as_array().ok_or("expected an array")? {
                    self.json_value(&f.ty, v, depth)?;
                }
            } else {
                self.json_value(&f.ty, v, depth)?;
            }
        }
        match fields
            .iter()
            .find(|f| f.required && !o.contains_key(&f.name) && !o.contains_key(&camel(&f.name)))
        {
            Some(f) => Err(format!("missing required field {}", f.name)),
            None => Ok(()),
        }
    }

    fn json_value(&self, ty: &str, v: &Value, depth: usize) -> Result<(), String> {
        let integer = |min: i128, max: i128| {
            let n = v
                .as_i64()
                .map(i128::from)
                .or_else(|| v.as_u64().map(i128::from))
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()));
            n.is_some_and(|n| n >= min && n <= max)
        };
        let ok = match ty {
            "double" | "float" => {
                v.is_number()
                    || matches!(v.as_str(), Some("NaN" | "Infinity" | "-Infinity"))
                    || v.as_str().is_some_and(|s| s.parse::<f64>().is_ok())
            }
            "int32" | "sint32" | "sfixed32" => integer(i32::MIN.into(), i32::MAX.into()),
            "uint32" | "fixed32" => integer(0, u32::MAX.into()),
            "int64" | "sint64" | "sfixed64" => integer(i64::MIN.into(), i64::MAX.into()),
            "uint64" | "fixed64" => integer(0, u64::MAX.into()),
            "bool" => v.is_boolean(),
            "string" => v.is_string(),
            "bytes" => v
                .as_str()
                .is_some_and(|s| base64::engine::general_purpose::STANDARD.decode(s).is_ok()),
            _ => match self.enums.get(ty) {
                Some(values) => match v.as_str() {
                    Some(s) => values.iter().any(|x| x.0 == s),
                    None => v.is_i64(),
                },
                None => return self.json(ty, v, depth + 1),
            },
        };
        ok.then_some(())
            .ok_or_else(|| format!("expected a value of type {}", ty.trim_start_matches('.')))
    }

    fn wire_type(&self, ty: &str) -> u64 {
        match ty {
            "double" | "fixed64" | "sfixed64" => 1,
            "float" | "fixed32" | "sfixed32" => 5,
            "int32" | "int64" | "uint32" | "uint64" | "sint32" | "sint64" | "bool" => 0,
            "string" | "bytes" => 2,
            _ if self.enums.contains_key(ty) => 0,
            _ => 2,
        }
    }

    fn binary(&self, message: &str, mut data: &[u8], depth: usize) -> Result<(), String> {
        if depth > DEPTH {
            return Err("value nests too deeply".into());
        }
        let fields = &self.messages[message];
        let mut seen = Vec::new();
        while !data.is_empty() {
            let tag = varint(&mut data)?;
            let (number, wire) = (tag >> 3, tag & 7);
            let f = fields
                .iter()
                .find(|f| f.number == number)
                .ok_or_else(|| format!("unknown field number {number}"))?;
            seen.push(number);
            let want = if f.map_key.is_some() {
                2
            } else {
                self.wire_type(&f.ty)
            };
            let packed = f.repeated && wire == 2 && want != 2;
            if wire != want && !packed {
                return Err(format!("wrong wire type for field {}", f.name));
            }
            match wire {
                0 => {
                    varint(&mut data)?;
                }
                1 => {
                    take(&mut data, 8)?;
                }
                5 => {
                    take(&mut data, 4)?;
                }
                2 => {
                    let n = usize::try_from(varint(&mut data)?).map_err(|_| "length too large")?;
                    let mut body = take(&mut data, n)?;
                    if packed {
                        while !body.is_empty() {
                            match want {
                                0 => {
                                    varint(&mut body)?;
                                }
                                1 => {
                                    take(&mut body, 8)?;
                                }
                                _ => {
                                    take(&mut body, 4)?;
                                }
                            }
                        }
                    } else if let Some(key) = &f.map_key {
                        self.entry(key, &f.ty, body, depth)?;
                    } else if f.ty == "string" {
                        std::str::from_utf8(body).map_err(|_| "string is not UTF-8")?;
                    } else if f.ty != "bytes" {
                        self.binary(&f.ty, body, depth + 1)?;
                    }
                }
                _ => return Err("unsupported wire type".into()),
            }
        }
        match fields
            .iter()
            .find(|f| f.required && !seen.contains(&f.number))
        {
            Some(f) => Err(format!("missing required field {}", f.name)),
            None => Ok(()),
        }
    }

    /// A map entry is a message with the key as field 1 and the value as field 2.
    fn entry(&self, key: &str, value: &str, data: &[u8], depth: usize) -> Result<(), String> {
        let field = |name: &str, number, ty: &str| Field {
            name: name.into(),
            number,
            ty: ty.into(),
            repeated: false,
            required: false,
            map_key: None,
        };
        let entry = Proto {
            root: ".entry".into(),
            messages: self
                .messages
                .clone()
                .into_iter()
                .chain([(
                    ".entry".to_string(),
                    vec![field("key", 1, key), field("value", 2, value)],
                )])
                .collect(),
            enums: self.enums.clone(),
        };
        entry.binary(".entry", data, depth + 1)
    }
}

fn camel(name: &str) -> String {
    let mut out = String::new();
    let mut up = false;
    for c in name.chars() {
        if c == '_' {
            up = true;
        } else if up {
            out.extend(c.to_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn avro_in_both_encodings() {
        let d = parse(
            "AVRO",
            r#"{"type":"record","name":"S","fields":[{"name":"a","type":"string"},
                {"name":"n","type":["null","long"]},{"name":"l","type":{"type":"array","items":"int"}}]}"#,
        )
        .unwrap();
        assert!(d
            .check("JSON", br#"{"a":"x","n":{"long":3},"l":[1]}"#)
            .is_ok());
        assert!(d.check("JSON", br#"{"a":1,"n":null,"l":[]}"#).is_err());
        assert!(d.check("BINARY", &[2, b'x', 2, 6, 2, 2, 0]).is_ok());
        assert!(d.check("BINARY", &[2, b'x', 4]).is_err());
    }

    #[test]
    fn protobuf_in_both_encodings() {
        let d = parse(
            "PROTOCOL_BUFFER",
            "syntax = \"proto3\"; message M { string name = 1; repeated int32 n = 2; \
             Inner in = 3; map<string, int64> m = 4; message Inner { bool ok = 1; } }",
        )
        .unwrap();
        assert!(d
            .check(
                "JSON",
                br#"{"name":"x","n":[1],"in":{"ok":true},"m":{"a":"2"}}"#
            )
            .is_ok());
        assert!(d.check("JSON", br#"{"nope":1}"#).is_err());
        let data = [
            10, 1, b'x', 18, 2, 1, 2, 26, 2, 8, 1, 34, 5, 10, 1, b'a', 16, 2,
        ];
        assert!(d.check("BINARY", &data).is_ok());
        assert!(d.check("BINARY", &[8, 1]).is_err());
        assert!(parse("PROTOCOL_BUFFER", "message A {} message B {}").is_err());
    }
}
