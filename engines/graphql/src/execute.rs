//! Execution of a validated operation. Fields run one after another, in selection order.

use crate::ast::*;
use crate::schema::{Field, Kind, Schema, TypeDef};
use crate::validate::{aws_scalar, coerce_inputs, literal, validate};
use serde_json::{json, Map};
use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;

type Json = serde_json::Value;

/// Fields one response may hold, which bounds what a small document can be made to compute.
const MAX_FIELDS: usize = 20_000;

#[derive(Clone, Debug)]
pub struct FieldRequest<'a> {
    pub parent_type: &'a str,
    pub field: &'a Field,
    /// Coerced arguments.
    pub args: &'a Map<String, Json>,
    /// The parent value; null for a root field.
    pub source: &'a Json,
    pub variables: &'a Map<String, Json>,
    /// The response names selected below this field, as `a`, `a/b`.
    pub selection_list: &'a [String],
    pub path: &'a [Json],
    pub pos_line: u32,
    pub pos_column: u32,
    /// 1 for a root field.
    pub depth: usize,
}

#[derive(Clone, Debug)]
pub struct FieldError {
    pub message: String,
    pub error_type: Option<String>,
    pub data: Json,
    pub error_info: Json,
}

impl FieldError {
    pub fn new(message: impl Into<String>, error_type: impl Into<String>) -> FieldError {
        FieldError {
            message: message.into(),
            error_type: Some(error_type.into()),
            data: Json::Null,
            error_info: Json::Null,
        }
    }
}

/// The value of a field and the errors raised on the way; a failed field has a null value.
#[derive(Clone, Debug, Default)]
pub struct Failure {
    pub value: Json,
    pub errors: Vec<FieldError>,
}

#[async_trait::async_trait]
pub trait Resolve: Send {
    /// `None`: nothing resolves this field, so it is read from the parent value.
    async fn resolve(&mut self, request: FieldRequest<'_>) -> Option<Failure>;
}

#[derive(Debug, Default)]
pub struct Response {
    /// `None` when the request was refused before execution.
    pub data: Option<Json>,
    pub errors: Vec<Json>,
}

impl Response {
    fn refused(errors: Vec<(String, Option<Pos>)>) -> Response {
        Response {
            data: None,
            errors: errors
                .into_iter()
                .map(|(message, pos)| {
                    let locations: Vec<Json> = pos
                        .filter(|p| p.line > 0)
                        .map(|p| json!({"line": p.line, "column": p.column, "sourceName": null}))
                        .into_iter()
                        .collect();
                    json!({"message": message, "locations": locations})
                })
                .collect(),
        }
    }

    pub fn body(&self) -> Json {
        let mut out = json!({ "data": self.data });
        if !self.errors.is_empty() {
            out["errors"] = json!(self.errors);
        }
        out
    }
}

struct Run<'a> {
    schema: &'a Schema,
    doc: &'a Document,
    variables: Map<String, Json>,
    errors: Vec<Json>,
    fields: usize,
}

/// A field that could not be null was: the nearest nullable parent becomes null.
struct Null;

type Pending<'f, T> = Pin<Box<dyn Future<Output = T> + Send + 'f>>;

/// The operation `name` picks from `doc`.
pub fn select_operation<'d>(
    doc: &'d Document,
    name: Option<&str>,
) -> Result<&'d Operation, String> {
    match name.filter(|n| !n.is_empty()) {
        Some(n) => doc
            .operations
            .iter()
            .find(|o| o.name.as_deref() == Some(n))
            .ok_or_else(|| format!("Unknown operation named '{n}'.")),
        None if doc.operations.len() == 1 => Ok(&doc.operations[0]),
        None => Err("Must provide operation name if query contains multiple operations.".into()),
    }
}

pub async fn execute(
    schema: &Schema,
    doc: &Document,
    operation_name: Option<&str>,
    variables: &Map<String, Json>,
    resolver: &mut dyn Resolve,
) -> Response {
    let op = match select_operation(doc, operation_name) {
        Ok(op) => op,
        Err(e) => return Response::refused(vec![(e, None)]),
    };
    if let Err(errors) = validate(schema, doc, op) {
        return Response::refused(errors);
    }
    let mut values = Map::new();
    for v in &op.variables {
        let given = variables
            .get(&v.name)
            .cloned()
            .or_else(|| v.default.as_ref().and_then(|d| literal(d, &Map::new())));
        match given {
            // Arguments are coerced where they are used; this only rejects bad input early.
            Some(value) => match crate::validate::coerce(schema, &v.ty, &value) {
                Ok(_) => {
                    values.insert(v.name.clone(), value);
                }
                Err(e) => {
                    return Response::refused(vec![(
                        format!("Variable '{}' has an invalid value: {e}", v.name),
                        None,
                    )])
                }
            },
            None if v.ty.is_non_null() => {
                return Response::refused(vec![(
                    format!("Variable '{}' of type {} was not provided", v.name, v.ty),
                    None,
                )])
            }
            None => {}
        }
    }
    let Some(root) = schema.root(op.kind).and_then(|r| schema.get(r)) else {
        return Response::refused(vec![("no root type".into(), None)]);
    };
    let mut run = Run {
        schema,
        doc,
        variables: values,
        errors: Vec::new(),
        fields: 0,
    };
    let data = run
        .object(
            root,
            &[&op.selections],
            &Json::Null,
            Vec::new(),
            1,
            resolver,
        )
        .await;
    Response {
        data: Some(data.unwrap_or(Json::Null)),
        errors: run.errors,
    }
}

impl<'a> Run<'a> {
    fn skipped(&self, directives: &[Directive]) -> bool {
        directives.iter().any(|d| {
            let on = d
                .arg("if")
                .and_then(|v| literal(v, &self.variables))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            (d.name == "skip" && on) || (d.name == "include" && !on)
        })
    }

    /// The fields selected on `object`, by response name, in order of first appearance.
    fn collect<'s>(
        &self,
        object: &str,
        selections: &'s [Selection],
        seen: &mut BTreeSet<&'s str>,
        out: &mut Vec<(&'s str, Vec<&'s FieldSelection>)>,
    ) where
        'a: 's,
    {
        for s in selections {
            match s {
                Selection::Field(f) if !self.skipped(&f.directives) => {
                    match out.iter_mut().find(|(k, _)| *k == f.key()) {
                        Some((_, all)) => all.push(f),
                        None => out.push((f.key(), vec![f])),
                    }
                }
                Selection::Inline {
                    on,
                    directives,
                    selections,
                } if !self.skipped(directives) => {
                    if on.as_ref().is_none_or(|c| self.schema.applies(object, c)) {
                        self.collect(object, selections, seen, out);
                    }
                }
                Selection::Spread { name, directives } if !self.skipped(directives) => {
                    let doc: &'a Document = self.doc;
                    if let Some(f) = doc.fragments.get(name) {
                        if self.schema.applies(object, &f.on) && seen.insert(name) {
                            self.collect(object, &f.selections, seen, out);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn selection_list(&self, ty: &str, sets: &[&[Selection]], prefix: &str, out: &mut Vec<String>) {
        if out.len() > 500 || prefix.matches('/').count() > 8 {
            return;
        }
        let Some(def) = self.schema.get(ty) else {
            return;
        };
        let objects: Vec<&TypeDef> = self.schema.object_types_of(&def.name).collect();
        for object in objects {
            let mut fields = Vec::new();
            let mut seen = BTreeSet::new();
            for set in sets {
                self.collect(&object.name, set, &mut seen, &mut fields);
            }
            for (key, all) in fields {
                let name = format!("{prefix}{key}");
                if !out.contains(&name) {
                    out.push(name.clone());
                }
                if let Some(f) = object.field(&all[0].name) {
                    let below: Vec<&[Selection]> =
                        all.iter().map(|f| f.selections.as_slice()).collect();
                    self.selection_list(f.ty.name(), &below, &format!("{name}/"), out);
                }
            }
        }
    }

    fn fail(&mut self, error: FieldError, path: &[Json], pos: Pos) {
        if self.errors.len() >= 100 {
            return;
        }
        self.errors.push(json!({
            "path": path,
            "data": error.data,
            "errorType": error.error_type,
            "errorInfo": error.error_info,
            "locations": [{"line": pos.line, "column": pos.column, "sourceName": null}],
            "message": error.message,
        }));
    }

    fn object<'f>(
        &'f mut self,
        object: &'f TypeDef,
        sets: &'f [&'f [Selection]],
        source: &'f Json,
        path: Vec<Json>,
        depth: usize,
        resolver: &'f mut dyn Resolve,
    ) -> Pending<'f, Result<Json, Null>>
    where
        'a: 'f,
    {
        Box::pin(async move {
            let mut fields = Vec::new();
            let mut seen = BTreeSet::new();
            for set in sets {
                self.collect(&object.name, set, &mut seen, &mut fields);
            }
            let mut out = Map::new();
            for (key, all) in fields {
                let field = all[0];
                if field.name == "__typename" {
                    out.insert(key.into(), json!(object.name));
                    continue;
                }
                let mut path = path.clone();
                path.push(json!(key));
                self.fields += 1;
                if self.fields > MAX_FIELDS {
                    self.fail(
                        FieldError::new("The response has too many fields", "LimitExceeded"),
                        &path,
                        field.pos,
                    );
                    return Err(Null);
                }
                let Some(def) = object.field(&field.name) else {
                    continue;
                };
                let below: Vec<&[Selection]> =
                    all.iter().map(|f| f.selections.as_slice()).collect();
                let value = match self.arguments(def, field) {
                    Ok(args) => {
                        match self
                            .value_of(
                                object, def, &args, source, &below, &path, field.pos, depth,
                                resolver,
                            )
                            .await
                        {
                            Some(v) => v,
                            None => Json::Null,
                        }
                    }
                    Err(e) => {
                        self.fail(FieldError::new(e, "BadArgument"), &path, field.pos);
                        Json::Null
                    }
                };
                let completed = self
                    .complete(&def.ty, value, &below, path, field.pos, depth, resolver)
                    .await?;
                out.insert(key.into(), completed);
            }
            Ok(Json::Object(out))
        })
    }

    fn arguments(&self, def: &Field, field: &FieldSelection) -> Result<Map<String, Json>, String> {
        let given: Map<String, Json> = field
            .args
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), literal(v, &self.variables)?)))
            .collect();
        coerce_inputs(self.schema, &def.args, &given, &def.name)
    }

    #[allow(clippy::too_many_arguments)]
    async fn value_of(
        &mut self,
        object: &TypeDef,
        def: &Field,
        args: &Map<String, Json>,
        source: &Json,
        below: &[&[Selection]],
        path: &[Json],
        pos: Pos,
        depth: usize,
        resolver: &mut dyn Resolve,
    ) -> Option<Json> {
        if object.name.starts_with("__") || def.name.starts_with("__") {
            return crate::introspect::resolve(self.schema, &object.name, &def.name, args, source);
        }
        let mut selected = Vec::new();
        self.selection_list(def.ty.name(), below, "", &mut selected);
        let resolved = resolver
            .resolve(FieldRequest {
                parent_type: &object.name,
                field: def,
                args,
                source,
                variables: &self.variables,
                selection_list: &selected,
                path,
                pos_line: pos.line,
                pos_column: pos.column,
                depth,
            })
            .await;
        match resolved {
            Some(f) => {
                for e in f.errors {
                    self.fail(e, path, pos);
                }
                Some(f.value)
            }
            None => source.get(&def.name).cloned(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn complete<'f>(
        &'f mut self,
        ty: &'f Type,
        value: Json,
        sets: &'f [&'f [Selection]],
        path: Vec<Json>,
        pos: Pos,
        depth: usize,
        resolver: &'f mut dyn Resolve,
    ) -> Pending<'f, Result<Json, Null>>
    where
        'a: 'f,
    {
        Box::pin(async move {
            if let Type::NonNull(inner) = ty {
                let errors = self.errors.len();
                let v = self
                    .complete(inner, value, sets, path.clone(), pos, depth, resolver)
                    .await;
                return match v {
                    Ok(v) if !v.is_null() => Ok(v),
                    _ => {
                        if self.errors.len() == errors
                            && !self.errors.iter().any(|e| e["path"] == json!(path))
                        {
                            self.fail(
                                FieldError::new(
                                    format!("Cannot return null for non-nullable type: {ty}"),
                                    "NonNullFieldWasNull",
                                ),
                                &path,
                                pos,
                            );
                        }
                        Err(Null)
                    }
                };
            }
            if value.is_null() {
                return Ok(Json::Null);
            }
            if let Type::List(inner) = ty {
                let Json::Array(items) = value else {
                    self.fail(
                        FieldError::new("Expected a list", "MappingTemplate"),
                        &path,
                        pos,
                    );
                    return Ok(Json::Null);
                };
                let mut out = Vec::with_capacity(items.len());
                for (i, item) in items.into_iter().enumerate() {
                    let mut p = path.clone();
                    p.push(json!(i));
                    self.fields += 1;
                    if self.fields > MAX_FIELDS {
                        self.fail(
                            FieldError::new("The response has too many fields", "LimitExceeded"),
                            &p,
                            pos,
                        );
                        return Ok(Json::Null);
                    }
                    match self
                        .complete(inner, item, sets, p, pos, depth, resolver)
                        .await
                    {
                        Ok(v) => out.push(v),
                        Err(Null) => return Ok(Json::Null),
                    }
                }
                return Ok(Json::Array(out));
            }
            let schema: &'a Schema = self.schema;
            let Some(def) = schema.get(ty.name()) else {
                return Ok(Json::Null);
            };
            let serialize_error = |run: &mut Run<'a>| {
                run.fail(
                    FieldError::new(
                        format!("Can't serialize value as {}", def.name),
                        "MappingTemplate",
                    ),
                    &path,
                    pos,
                );
                Ok(Json::Null)
            };
            match def.kind {
                Kind::Scalar => match output(&def.name, value) {
                    Some(v) => Ok(v),
                    None => serialize_error(self),
                },
                Kind::Enum => match value.as_str() {
                    Some(s) if def.values.iter().any(|v| v.name == s) => Ok(value),
                    _ => serialize_error(self),
                },
                _ => {
                    let object = match def.kind {
                        Kind::Object => Some(def),
                        _ => value["__typename"]
                            .as_str()
                            .and_then(|n| schema.get(n))
                            .filter(|o| {
                                o.kind == Kind::Object && schema.applies(&o.name, &def.name)
                            }),
                    };
                    let Some(object) = object else {
                        self.fail(
                            FieldError::new(
                                format!(
                                    "The value for the abstract type {} names no __typename of it",
                                    def.name
                                ),
                                "MappingTemplate",
                            ),
                            &path,
                            pos,
                        );
                        return Ok(Json::Null);
                    };
                    let v = self
                        .object(object, sets, &value, path, depth + 1, resolver)
                        .await;
                    Ok(v.unwrap_or(Json::Null))
                }
            }
        })
    }
}

fn output(name: &str, v: Json) -> Option<Json> {
    match name {
        "Int" => v
            .as_i64()
            .or_else(|| v.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))
            .filter(|n| i32::try_from(*n).is_ok())
            .map(|n| json!(n)),
        "Float" => v.is_number().then_some(v),
        "String" | "ID" => match v {
            Json::String(_) => Some(v),
            Json::Number(n) => Some(json!(n.to_string())),
            Json::Bool(b) => Some(json!(b.to_string())),
            _ => None,
        },
        "Boolean" => v.is_boolean().then_some(v),
        "AWSJSON" => Some(match v {
            Json::String(_) => v,
            other => json!(other.to_string()),
        }),
        "AWSTimestamp" => v.is_i64().then_some(v),
        n if n.starts_with("AWS") => v.as_str().is_some_and(|s| aws_scalar(n, s)).then_some(v),
        _ => Some(v),
    }
}
