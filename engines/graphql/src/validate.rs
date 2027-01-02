//! The checks an operation must pass before any resolver runs, and the coercion of input
//! values against their declared types.

use crate::ast::*;
use crate::schema::{InputValue, Kind, Schema, TypeDef};
use serde_json::{json, Map};
use std::collections::{BTreeMap, BTreeSet};

type Json = serde_json::Value;

/// A literal as JSON, with variables taken from `vars`; `None` when it is an unset variable.
pub(crate) fn literal(v: &Value, vars: &Map<String, Json>) -> Option<Json> {
    Some(match v {
        Value::Null => Json::Null,
        Value::Int(s) => s
            .parse::<i64>()
            .map_or_else(|_| json!(s.parse::<f64>().ok()), |n| json!(n)),
        Value::Float(s) => json!(s.parse::<f64>().ok()),
        Value::String(s) | Value::Enum(s) => json!(s),
        Value::Bool(b) => json!(b),
        Value::List(items) => Json::Array(
            items
                .iter()
                .map(|i| literal(i, vars).unwrap_or(Json::Null))
                .collect(),
        ),
        Value::Object(fields) => Json::Object(
            fields
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), literal(v, vars)?)))
                .collect(),
        ),
        Value::Variable(n) => vars.get(n)?.clone(),
    })
}

/// Checks a JSON value against an input type. Literals are told apart from variable values only
/// by the checks made on the document before this.
pub(crate) fn coerce(schema: &Schema, ty: &Type, v: &Json) -> Result<Json, String> {
    match ty {
        Type::NonNull(inner) => match v {
            Json::Null => Err(format!("a null value was given for {ty}")),
            _ => coerce(schema, inner, v),
        },
        _ if v.is_null() => Ok(Json::Null),
        Type::List(inner) => match v {
            Json::Array(items) => items
                .iter()
                .map(|i| coerce(schema, inner, i))
                .collect::<Result<_, _>>()
                .map(Json::Array),
            one => coerce(schema, inner, one).map(|x| json!([x])),
        },
        Type::Named(name) => {
            let def = schema
                .get(name)
                .ok_or_else(|| format!("unknown type {name}"))?;
            let bad = || Err(format!("{v} is not a valid {name}"));
            match def.kind {
                Kind::Enum => match v.as_str() {
                    Some(s) if def.values.iter().any(|x| x.name == s) => Ok(v.clone()),
                    _ => bad(),
                },
                Kind::InputObject => {
                    let Some(object) = v.as_object() else {
                        return bad();
                    };
                    if let Some(k) = object
                        .keys()
                        .find(|k| !def.inputs.iter().any(|f| f.name == **k))
                    {
                        return Err(format!("{name} has no field {k}"));
                    }
                    coerce_inputs(schema, &def.inputs, object, name).map(Json::Object)
                }
                Kind::Scalar => scalar(name, v).ok_or(()).or_else(|()| bad()),
                _ => bad(),
            }
        }
    }
}

/// Applies defaults and checks the given members of an argument list or input object.
pub(crate) fn coerce_inputs(
    schema: &Schema,
    defs: &[InputValue],
    given: &Map<String, Json>,
    of: &str,
) -> Result<Map<String, Json>, String> {
    let mut out = Map::new();
    for d in defs {
        let value = given
            .get(&d.name)
            .cloned()
            .or_else(|| d.default.as_ref().and_then(|v| literal(v, &Map::new())));
        match value {
            Some(v) => {
                let v = coerce(schema, &d.ty, &v).map_err(|e| format!("{of}.{}: {e}", d.name))?;
                out.insert(d.name.clone(), v);
            }
            None if d.ty.is_non_null() => {
                return Err(format!("{of}.{} of type {} is required", d.name, d.ty))
            }
            None => {}
        }
    }
    Ok(out)
}

fn scalar(name: &str, v: &Json) -> Option<Json> {
    let integer = |v: &Json| v.as_i64().filter(|n| i32::try_from(*n).is_ok());
    match name {
        "Int" => integer(v).map(|n| json!(n)),
        "Float" => v.is_number().then(|| v.clone()),
        "String" => v.is_string().then(|| v.clone()),
        "Boolean" => v.is_boolean().then(|| v.clone()),
        "ID" => match v {
            Json::String(_) => Some(v.clone()),
            Json::Number(n) if n.is_i64() => Some(json!(n.to_string())),
            _ => None,
        },
        // A JSON document written as a string reaches resolvers as the value it holds.
        "AWSJSON" => v.as_str().and_then(|s| serde_json::from_str(s).ok()),
        "AWSTimestamp" => v.is_i64().then(|| v.clone()),
        n if n.starts_with("AWS") => v.as_str().filter(|s| aws_scalar(n, s)).map(|s| json!(s)),
        _ => Some(v.clone()),
    }
}

/// The formats of the string scalars AppSync adds.
pub(crate) fn aws_scalar(name: &str, s: &str) -> bool {
    let shape = |s: &str, pattern: &str| {
        s.len() == pattern.len()
            && s.bytes().zip(pattern.bytes()).all(|(c, p)| match p {
                b'9' => c.is_ascii_digit(),
                _ => c == p,
            })
    };
    let zone = |z: &str| {
        z == "Z" || shape(z, "+99:99") || shape(z, "-99:99") || {
            shape(z, "+99:99:99") || shape(z, "-99:99:99")
        }
    };
    let date = |s: &str| {
        let (d, z) = s.split_at(s.len().min(10));
        shape(d, "9999-99-99") && (z.is_empty() || zone(z))
    };
    let time = |s: &str| {
        let end = s.find(['Z', '+', '-']).unwrap_or(s.len());
        let (t, z) = s.split_at(end);
        let (clock, fraction) = match t.split_once('.') {
            Some((c, f)) => (c, Some(f)),
            None => (t, None),
        };
        (shape(clock, "99:99") || shape(clock, "99:99:99"))
            && fraction.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
            && (z.is_empty() || zone(z))
    };
    match name {
        "AWSDate" => date(s),
        "AWSTime" => time(s),
        "AWSDateTime" => s
            .split_once('T')
            .is_some_and(|(d, t)| shape(d, "9999-99-99") && time(t) && t.contains(['Z', '+', '-'])),
        "AWSEmail" => s.split_once('@').is_some_and(|(l, d)| {
            !l.is_empty() && d.contains('.') && !d.contains('@') && !s.contains(char::is_whitespace)
        }),
        "AWSURL" => s.contains(':') && !s.contains(char::is_whitespace),
        "AWSPhone" => {
            s.len() >= 7
                && s.chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | ' ' | '(' | ')'))
        }
        "AWSIPAddress" => {
            let (ip, mask) = match s.split_once('/') {
                Some((ip, m)) => (ip, Some(m)),
                None => (s, None),
            };
            ip.parse::<std::net::IpAddr>().is_ok()
                && mask.is_none_or(|m| m.parse::<u8>().is_ok_and(|m| m <= 128))
        }
        _ => true,
    }
}

struct Check<'a> {
    schema: &'a Schema,
    doc: &'a Document,
    variables: &'a [VariableDef],
    /// Fragments already checked, and those being checked.
    done: BTreeSet<&'a str>,
    open: BTreeSet<&'a str>,
    errors: Vec<(String, Option<Pos>)>,
}

impl<'a> Check<'a> {
    fn error(&mut self, message: String, pos: Option<Pos>) {
        if self.errors.len() < 100 {
            self.errors.push((message, pos));
        }
    }

    /// A literal or variable used where `ty` is expected.
    fn value(&mut self, v: &Value, ty: &Type, has_default: bool, pos: Pos) {
        match v {
            Value::Variable(n) => {
                let Some(var) = self.variables.iter().find(|x| x.name == *n) else {
                    return self.error(
                        format!("Validation error of type UndefinedVariable: ${n} is not defined"),
                        Some(pos),
                    );
                };
                let defaulted =
                    has_default || var.default.as_ref().is_some_and(|d| *d != Value::Null);
                if !compatible(&var.ty, ty, defaulted) {
                    self.error(
                        format!("Validation error of type VariableTypeMismatch: ${n} of type {} is used as {ty}", var.ty),
                        Some(pos),
                    );
                }
            }
            Value::Null if ty.is_non_null() => self.error(
                format!("Validation error of type WrongType: null is not a {ty}"),
                Some(pos),
            ),
            Value::Null => {}
            _ => {
                let inner = match ty {
                    Type::NonNull(t) => t,
                    t => t,
                };
                if let Type::List(item) = inner {
                    match v {
                        Value::List(items) => {
                            for i in items {
                                self.value(i, item, false, pos);
                            }
                        }
                        one => self.value(one, item, false, pos),
                    }
                    return;
                }
                let name = inner.name();
                let Some(def) = self.schema.get(name) else {
                    return;
                };
                let ok = match (def.kind, v) {
                    (Kind::InputObject, Value::Object(fields)) => {
                        for (k, x) in fields {
                            match def.inputs.iter().find(|f| f.name == *k) {
                                Some(f) => self.value(x, &f.ty, f.default.is_some(), pos),
                                None => self.error(
                                    format!("Validation error of type WrongType: {name} has no field {k}"),
                                    Some(pos),
                                ),
                            }
                        }
                        for f in &def.inputs {
                            if f.ty.is_non_null()
                                && f.default.is_none()
                                && !fields.iter().any(|(k, _)| *k == f.name)
                            {
                                self.error(
                                    format!(
                                        "Validation error of type WrongType: {name}.{} is required",
                                        f.name
                                    ),
                                    Some(pos),
                                );
                            }
                        }
                        true
                    }
                    (Kind::InputObject, _) => false,
                    (Kind::Enum, Value::Enum(s)) => def.values.iter().any(|x| x.name == *s),
                    (Kind::Enum, _) => false,
                    (Kind::Scalar, Value::Enum(_)) => false,
                    (Kind::Scalar, _) => match name {
                        "Int" => matches!(v, Value::Int(_)),
                        "Float" => matches!(v, Value::Int(_) | Value::Float(_)),
                        "String" => matches!(v, Value::String(_)),
                        "ID" => matches!(v, Value::Int(_) | Value::String(_)),
                        "Boolean" => matches!(v, Value::Bool(_)),
                        _ => true,
                    },
                    _ => false,
                };
                let checked = match (ok, def.kind, literal(v, &Map::new())) {
                    (true, Kind::Scalar, Some(j)) => coerce(self.schema, inner, &j).is_ok(),
                    (ok, ..) => ok,
                };
                if !checked {
                    self.error(
                        format!(
                            "Validation error of type WrongType: the value is not a valid {name}"
                        ),
                        Some(pos),
                    );
                }
            }
        }
    }

    fn directives(&mut self, directives: &[Directive], pos: Pos) {
        for d in directives {
            if d.name != "skip" && d.name != "include" {
                self.error(
                    format!(
                        "Validation error of type UnknownDirective: Unknown directive {}",
                        d.name
                    ),
                    Some(pos),
                );
                continue;
            }
            match d.arg("if") {
                Some(v) if d.args.len() == 1 => {
                    let ty = Type::NonNull(Box::new(Type::Named("Boolean".into())));
                    self.value(v, &ty, false, pos);
                }
                _ => self.error(
                    format!("Validation error: @{} takes the argument 'if'", d.name),
                    Some(pos),
                ),
            }
        }
    }

    fn selections(&mut self, on: &'a TypeDef, selections: &'a [Selection]) {
        for s in selections {
            match s {
                Selection::Field(f) => {
                    self.directives(&f.directives, f.pos);
                    if f.name == "__typename" {
                        if !f.selections.is_empty() || !f.args.is_empty() {
                            self.error(
                                "Validation error: __typename takes neither arguments nor selections".into(),
                                Some(f.pos),
                            );
                        }
                        continue;
                    }
                    let Some(def) = on.field(&f.name) else {
                        self.error(
                            format!(
                                "Validation error of type FieldUndefined: Field '{}' in type '{}' is undefined @ '{}'",
                                f.name, on.name, f.name
                            ),
                            Some(f.pos),
                        );
                        continue;
                    };
                    for (name, value) in &f.args {
                        match def.args.iter().find(|a| a.name == *name) {
                            Some(a) => self.value(value, &a.ty, a.default.is_some(), f.pos),
                            None => self.error(
                                format!("Validation error of type UnknownArgument: Unknown field argument {name} @ '{}'", f.name),
                                Some(f.pos),
                            ),
                        }
                    }
                    for a in &def.args {
                        if a.ty.is_non_null()
                            && a.default.is_none()
                            && !f.args.iter().any(|(n, _)| *n == a.name)
                        {
                            self.error(
                                format!("Validation error of type MissingFieldArgument: Missing field argument {} @ '{}'", a.name, f.name),
                                Some(f.pos),
                            );
                        }
                    }
                    let Some(inner) = self.schema.get(def.ty.name()) else {
                        continue;
                    };
                    let leaf = matches!(inner.kind, Kind::Scalar | Kind::Enum);
                    if leaf != f.selections.is_empty() {
                        let rule = if leaf {
                            "SubSelectionNotAllowed"
                        } else {
                            "SubSelectionRequired"
                        };
                        self.error(
                            format!(
                                "Validation error of type {rule}: field '{}' of type {}",
                                f.name, def.ty
                            ),
                            Some(f.pos),
                        );
                    } else if !leaf {
                        self.selections(inner, &f.selections);
                    }
                }
                Selection::Inline {
                    on: condition,
                    directives,
                    selections,
                } => {
                    self.directives(directives, Pos::default());
                    let target = match condition {
                        Some(c) => self.condition(on, c),
                        None => Some(on),
                    };
                    if let Some(t) = target {
                        self.selections(t, selections);
                    }
                }
                Selection::Spread { name, directives } => {
                    self.directives(directives, Pos::default());
                    let doc = self.doc;
                    let Some(fragment) = doc.fragments.get(name) else {
                        self.error(
                            format!("Validation error of type UndefinedFragment: Undefined fragment {name}"),
                            None,
                        );
                        continue;
                    };
                    if self.open.contains(name.as_str()) {
                        self.error(
                            format!("Validation error of type FragmentCycle: fragment {name} spreads itself"),
                            None,
                        );
                        continue;
                    }
                    if let Some(t) = self.condition(on, &fragment.on) {
                        if !self.done.contains(name.as_str()) {
                            self.open.insert(name);
                            self.selections(t, &fragment.selections);
                            self.open.remove(name.as_str());
                            self.done.insert(name);
                        }
                    }
                }
            }
        }
    }

    fn condition(&mut self, on: &TypeDef, condition: &str) -> Option<&'a TypeDef> {
        let schema = self.schema;
        let target = schema.get(condition).filter(|t| {
            matches!(t.kind, Kind::Object | Kind::Interface | Kind::Union)
                && schema
                    .object_types_of(condition)
                    .any(|o| schema.applies(&o.name, &on.name))
        });
        if target.is_none() {
            self.error(
                format!(
                    "Validation error of type InvalidFragmentType: a fragment on {condition} cannot be spread on {}",
                    on.name
                ),
                None,
            );
        }
        target
    }
}

fn compatible(given: &Type, wanted: &Type, defaulted: bool) -> bool {
    match (given, wanted) {
        (Type::NonNull(g), Type::NonNull(w)) => compatible(g, w, false),
        (_, Type::NonNull(w)) => defaulted && compatible(given, w, false),
        (Type::NonNull(g), w) => compatible(g, w, false),
        (Type::List(g), Type::List(w)) => compatible(g, w, false),
        (Type::Named(g), Type::Named(w)) => g == w,
        _ => false,
    }
}

pub(crate) fn validate(
    schema: &Schema,
    doc: &Document,
    op: &Operation,
) -> Result<(), Vec<(String, Option<Pos>)>> {
    let mut check = Check {
        schema,
        doc,
        variables: &op.variables,
        done: BTreeSet::new(),
        open: BTreeSet::new(),
        errors: Vec::new(),
    };
    let mut names = BTreeMap::new();
    for o in &doc.operations {
        if names.insert(o.name.as_deref(), ()).is_some()
            || (o.name.is_none() && doc.operations.len() > 1)
        {
            check.error(
                "Validation error: operations need distinct names, and an unnamed one must be alone"
                    .into(),
                None,
            );
        }
    }
    for v in &op.variables {
        match schema.get(v.ty.name()).map(|t| t.kind) {
            Some(Kind::Scalar | Kind::Enum | Kind::InputObject) => {}
            _ => check.error(
                format!(
                    "Validation error of type NonInputTypeOnVariable: ${}",
                    v.name
                ),
                None,
            ),
        }
    }
    match schema.root(op.kind).and_then(|r| schema.get(r)) {
        Some(root) => check.selections(root, &op.selections),
        None => check.error(
            format!("Schema is not configured for {}s.", op.kind.word()),
            None,
        ),
    }
    match check.errors.is_empty() {
        true => Ok(()),
        false => Err(check.errors),
    }
}
