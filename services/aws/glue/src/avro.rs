//! Avro schemas: whether one is well formed, and whether a reader's schema can read data
//! written with a writer's, by the schema resolution rules of the Avro specification.

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const MAX_DEPTH: usize = 64;
const PRIMITIVES: [&str; 8] = [
    "null", "boolean", "int", "long", "float", "double", "bytes", "string",
];

#[derive(Debug)]
enum Node {
    Primitive(String),
    Record(Vec<Field>),
    Enum(BTreeSet<String>, bool),
    Fixed(u64),
    Array(Box<Node>),
    Map(Box<Node>),
    Union(Vec<Node>),
    Named(String),
}

#[derive(Debug)]
struct Field {
    name: String,
    aliases: Vec<String>,
    node: Node,
    has_default: bool,
}

#[derive(Debug)]
pub struct Schema {
    root: Node,
    /// Named types by unqualified name, with their aliases.
    named: BTreeMap<String, (Node, Vec<String>)>,
}

fn short(name: &str) -> String {
    name.rsplit('.').next().unwrap_or(name).to_string()
}

fn aliases(v: &Value) -> Vec<String> {
    v["aliases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(short)
        .collect()
}

fn valid_name(name: &str) -> bool {
    name.split('.').all(|part| {
        part.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

struct Parser {
    named: BTreeMap<String, (Node, Vec<String>)>,
    declared: BTreeSet<String>,
}

impl Parser {
    fn node(&mut self, v: &Value, depth: usize) -> Result<Node, String> {
        if depth > MAX_DEPTH {
            return Err("the schema is nested too deeply".into());
        }
        match v {
            Value::String(s) if PRIMITIVES.contains(&s.as_str()) => Ok(Node::Primitive(s.clone())),
            Value::String(s) => {
                let name = short(s);
                if self.declared.contains(&name) {
                    Ok(Node::Named(name))
                } else {
                    Err(format!("unknown type {s}"))
                }
            }
            Value::Array(branches) => {
                let branches = branches
                    .iter()
                    .map(|b| match b {
                        Value::Array(_) => Err("a union cannot hold a union".to_string()),
                        b => self.node(b, depth + 1),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(Node::Union(branches))
            }
            Value::Object(o) => {
                let kind = o.get("type").ok_or("a type is missing")?;
                let Some(kind) = kind.as_str() else {
                    return self.node(kind, depth + 1);
                };
                match kind {
                    "array" => Ok(Node::Array(Box::new(self.node(&v["items"], depth + 1)?))),
                    "map" => Ok(Node::Map(Box::new(self.node(&v["values"], depth + 1)?))),
                    "record" | "error" | "enum" | "fixed" => self.declare(kind, v, depth),
                    _ => self.node(&Value::String(kind.to_string()), depth + 1),
                }
            }
            _ => Err("a schema is a name, an object or a union".into()),
        }
    }

    fn declare(&mut self, kind: &str, v: &Value, depth: usize) -> Result<Node, String> {
        let full = v["name"]
            .as_str()
            .filter(|n| valid_name(n))
            .ok_or_else(|| format!("a {kind} needs a valid name"))?;
        let name = short(full);
        if !self.declared.insert(name.clone()) {
            return Err(format!("{name} is declared twice"));
        }
        let node = match kind {
            "enum" => {
                let symbols = v["symbols"]
                    .as_array()
                    .ok_or("an enum needs symbols")?
                    .iter()
                    .map(|s| {
                        s.as_str()
                            .filter(|s| valid_name(s))
                            .map(str::to_string)
                            .ok_or_else(|| "invalid enum symbol".to_string())
                    })
                    .collect::<Result<BTreeSet<_>, _>>()?;
                Node::Enum(symbols, v.get("default").is_some())
            }
            "fixed" => Node::Fixed(v["size"].as_u64().ok_or("a fixed needs a size")?),
            _ => {
                let mut fields: Vec<Field> = Vec::new();
                for f in v["fields"].as_array().ok_or("a record needs fields")? {
                    let field = f["name"]
                        .as_str()
                        .filter(|n| valid_name(n))
                        .ok_or("a field needs a valid name")?;
                    if fields.iter().any(|x| x.name == field) {
                        return Err(format!("field {field} is declared twice"));
                    }
                    let node = self.node(
                        f.get("type")
                            .ok_or_else(|| format!("field {field} needs a type"))?,
                        depth + 1,
                    )?;
                    fields.push(Field {
                        name: field.to_string(),
                        aliases: aliases(f),
                        node,
                        has_default: f.get("default").is_some(),
                    });
                }
                Node::Record(fields)
            }
        };
        self.named.insert(name.clone(), (node, aliases(v)));
        Ok(Node::Named(name))
    }
}

pub fn parse(text: &str) -> Result<Schema, String> {
    let v: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        // A bare primitive name is a schema too.
        Err(_) if PRIMITIVES.contains(&text.trim()) => Value::String(text.trim().to_string()),
        Err(e) => return Err(format!("the schema is not JSON: {e}")),
    };
    let mut p = Parser {
        named: BTreeMap::new(),
        declared: BTreeSet::new(),
    };
    let root = p.node(&v, 0)?;
    Ok(Schema {
        root,
        named: p.named,
    })
}

struct Check<'a> {
    reader: &'a Schema,
    writer: &'a Schema,
    seen: BTreeSet<(String, String)>,
}

impl Check<'_> {
    fn reads(&mut self, r: &Node, w: &Node) -> bool {
        match (r, w) {
            (_, Node::Union(branches)) => branches.iter().all(|w| self.reads(r, w)),
            (Node::Union(branches), _) => branches.iter().any(|r| self.reads(r, w)),
            (Node::Primitive(r), Node::Primitive(w)) => {
                r == w
                    || matches!(
                        (w.as_str(), r.as_str()),
                        ("int", "long" | "float" | "double")
                            | ("long", "float" | "double")
                            | ("float", "double")
                            | ("string", "bytes")
                            | ("bytes", "string")
                    )
            }
            (Node::Array(r), Node::Array(w)) | (Node::Map(r), Node::Map(w)) => self.reads(r, w),
            (Node::Named(rn), Node::Named(wn)) => {
                // A pair being checked already holds, so recursive types end.
                if !self.seen.insert((rn.clone(), wn.clone())) {
                    return true;
                }
                let (reader, writer) = (self.reader, self.writer);
                let (Some((r, names)), Some((w, _))) = (reader.named.get(rn), writer.named.get(wn))
                else {
                    return false;
                };
                if rn != wn && !names.contains(wn) {
                    return false;
                }
                match (r, w) {
                    (Node::Record(r), Node::Record(w)) => r.iter().all(|field| {
                        let matching = w
                            .iter()
                            .find(|x| x.name == field.name || field.aliases.contains(&x.name));
                        match matching {
                            Some(x) => self.reads(&field.node, &x.node),
                            None => field.has_default,
                        }
                    }),
                    (Node::Enum(r, default), Node::Enum(w, _)) => *default || w.is_subset(r),
                    (Node::Fixed(r), Node::Fixed(w)) => r == w,
                    _ => false,
                }
            }
            _ => false,
        }
    }
}

/// Whether data written with `writer` can be read with `reader`.
pub fn can_read(reader: &Schema, writer: &Schema) -> bool {
    Check {
        reader,
        writer,
        seen: BTreeSet::new(),
    }
    .reads(&reader.root, &writer.root)
}

#[cfg(test)]
mod tests {
    use super::{can_read, parse};

    fn record(fields: &str) -> super::Schema {
        parse(&format!(
            r#"{{"type":"record","name":"a.R","fields":[{fields}]}}"#
        ))
        .unwrap()
    }

    #[test]
    fn resolution() {
        let one = record(r#"{"name":"a","type":"int"}"#);
        let wider = record(r#"{"name":"a","type":"long"}"#);
        let added = record(r#"{"name":"a","type":"int"},{"name":"b","type":"string"}"#);
        let defaulted = record(
            r#"{"name":"a","type":"int"},{"name":"b","type":["null","string"],"default":null}"#,
        );
        assert!(can_read(&wider, &one) && !can_read(&one, &wider));
        assert!(!can_read(&added, &one) && can_read(&one, &added));
        assert!(can_read(&defaulted, &one) && can_read(&one, &defaulted));
        let list = record(r#"{"name":"next","type":["null","R"]}"#);
        assert!(can_read(&list, &list));
        assert!(parse(r#"{"type":"record","name":"R"}"#).is_err());
        assert!(parse(r#""nothing""#).is_err());
    }
}
