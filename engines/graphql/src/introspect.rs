//! `__schema` and `__type`. A value of a `__*` type is a small reference that names what it
//! stands for; its fields are computed when selected, so the type graph is never expanded.

use crate::ast::{Type, Value};
use crate::parse::{ParseError, Parser, SchemaDefinition};
use crate::schema::{Field, InputValue, Kind, Schema, TypeDef};
use serde_json::{json, Map};

type Json = serde_json::Value;

const TYPES: &str = "
type __Schema { description: String types: [__Type!]! queryType: __Type! mutationType: __Type subscriptionType: __Type directives: [__Directive!]! }
type __Type { kind: __TypeKind! name: String description: String specifiedByURL: String
  fields(includeDeprecated: Boolean = false): [__Field!] interfaces: [__Type!] possibleTypes: [__Type!]
  enumValues(includeDeprecated: Boolean = false): [__EnumValue!] inputFields(includeDeprecated: Boolean = false): [__InputValue!] ofType: __Type }
type __Field { name: String! description: String args(includeDeprecated: Boolean = false): [__InputValue!]! type: __Type! isDeprecated: Boolean! deprecationReason: String }
type __InputValue { name: String! description: String type: __Type! defaultValue: String isDeprecated: Boolean! deprecationReason: String }
type __EnumValue { name: String! description: String isDeprecated: Boolean! deprecationReason: String }
type __Directive { name: String! description: String locations: [__DirectiveLocation!]! args(includeDeprecated: Boolean = false): [__InputValue!]! isRepeatable: Boolean! onOperation: Boolean onFragment: Boolean onField: Boolean }
enum __TypeKind { SCALAR OBJECT INTERFACE UNION ENUM INPUT_OBJECT LIST NON_NULL }
enum __DirectiveLocation { QUERY MUTATION SUBSCRIPTION FIELD FRAGMENT_DEFINITION FRAGMENT_SPREAD INLINE_FRAGMENT VARIABLE_DEFINITION SCHEMA SCALAR OBJECT FIELD_DEFINITION ARGUMENT_DEFINITION INTERFACE UNION ENUM ENUM_VALUE INPUT_OBJECT INPUT_FIELD_DEFINITION }
";

pub(crate) fn add_types(schema: &mut Schema) -> Result<(), ParseError> {
    let mut p = Parser::new(TYPES)?;
    while !p.done() {
        if let SchemaDefinition::Type { mut def, .. } = p.definition()? {
            def.span = (0, 0);
            schema.insert(*def);
        }
    }
    let meta = |name: &str, ty: &str, args: Vec<InputValue>| Field {
        name: name.into(),
        description: None,
        args,
        ty: Type::Named(ty.into()),
        directives: Vec::new(),
    };
    let mut query = schema.get(&schema.query).cloned();
    if let Some(q) = query.as_mut() {
        q.fields.push(meta("__schema", "__Schema", Vec::new()));
        q.fields.push(meta(
            "__type",
            "__Type",
            vec![InputValue {
                name: "name".into(),
                description: None,
                ty: Type::NonNull(Box::new(Type::Named("String".into()))),
                default: None,
                directives: Vec::new(),
            }],
        ));
    }
    if let Some(q) = query {
        schema.insert(q);
    }
    Ok(())
}

fn named(name: &str) -> Json {
    json!({ "__name": name })
}

fn wrapped(t: &Type) -> Json {
    match t {
        Type::Named(n) => named(n),
        Type::List(i) => json!({ "__kind": "LIST", "__of": wrapped(i) }),
        Type::NonNull(i) => json!({ "__kind": "NON_NULL", "__of": wrapped(i) }),
    }
}

/// A value as it is written in a document.
fn print(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Int(s) | Value::Float(s) | Value::Enum(s) => s.clone(),
        Value::String(s) => json!(s).to_string(),
        Value::Bool(b) => b.to_string(),
        Value::List(l) => format!("[{}]", l.iter().map(print).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{k}: {}", print(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Variable(n) => format!("${n}"),
    }
}

fn deprecation(directives: &[crate::ast::Directive]) -> (bool, Json) {
    match directives.iter().find(|d| d.name == "deprecated") {
        Some(d) => match d.arg("reason") {
            Some(Value::String(s)) => (true, json!(s)),
            _ => (true, json!("No longer supported")),
        },
        None => (false, Json::Null),
    }
}

fn input_value(v: &InputValue) -> Json {
    let (deprecated, reason) = deprecation(&v.directives);
    json!({
        "name": v.name,
        "description": v.description,
        "type": wrapped(&v.ty),
        "defaultValue": v.default.as_ref().map(print),
        "isDeprecated": deprecated,
        "deprecationReason": reason,
    })
}

fn wants_deprecated(args: &Map<String, Json>) -> bool {
    args.get("includeDeprecated") == Some(&json!(true))
}

fn listed(all: &[InputValue], args: &Map<String, Json>) -> Json {
    all.iter()
        .filter(|v| wants_deprecated(args) || !deprecation(&v.directives).0)
        .map(input_value)
        .collect()
}

fn type_field(
    schema: &Schema,
    def: &TypeDef,
    field: &str,
    args: &Map<String, Json>,
) -> Option<Json> {
    let composite = matches!(def.kind, Kind::Object | Kind::Interface);
    Some(match field {
        "kind" => json!(def.kind.introspection()),
        "name" => json!(def.name),
        "description" => json!(def.description),
        "fields" if composite => def
            .fields
            .iter()
            .filter(|f| !f.name.starts_with("__"))
            .filter(|f| wants_deprecated(args) || !deprecation(&f.directives).0)
            .map(|f| {
                let (deprecated, reason) = deprecation(&f.directives);
                json!({
                    "name": f.name,
                    "description": f.description,
                    "args": f.args.iter().map(input_value).collect::<Vec<_>>(),
                    "type": wrapped(&f.ty),
                    "isDeprecated": deprecated,
                    "deprecationReason": reason,
                })
            })
            .collect(),
        "interfaces" if composite => def.interfaces.iter().map(|i| named(i)).collect(),
        "possibleTypes" if matches!(def.kind, Kind::Interface | Kind::Union) => schema
            .object_types_of(&def.name)
            .map(|t| named(&t.name))
            .collect(),
        "enumValues" if def.kind == Kind::Enum => def
            .values
            .iter()
            .filter(|v| wants_deprecated(args) || !deprecation(&v.directives).0)
            .map(|v| {
                let (deprecated, reason) = deprecation(&v.directives);
                json!({
                    "name": v.name,
                    "description": v.description,
                    "isDeprecated": deprecated,
                    "deprecationReason": reason,
                })
            })
            .collect(),
        "inputFields" if def.kind == Kind::InputObject => listed(&def.inputs, args),
        _ => Json::Null,
    })
}

fn directives(schema: &Schema) -> Json {
    let condition = |name: &str, description: &str| {
        json!({
            "name": name,
            "description": description,
            "locations": ["FIELD", "FRAGMENT_SPREAD", "INLINE_FRAGMENT"],
            "args": [{"name": "if", "type": wrapped(&Type::NonNull(Box::new(Type::Named("Boolean".into())))),
                      "isDeprecated": false}],
            "isRepeatable": false, "onOperation": false, "onFragment": true, "onField": true,
        })
    };
    let mut out = vec![
        condition("include", "Directs the executor to include this field or fragment only when the `if` argument is true"),
        condition("skip", "Directs the executor to skip this field or fragment when the `if` argument is true."),
    ];
    out.extend(schema.directives.iter().map(|d| {
        json!({
            "name": d.name,
            "description": d.description,
            "locations": d.locations,
            "args": d.args.iter().map(input_value).collect::<Vec<_>>(),
            "isRepeatable": false, "onOperation": false, "onFragment": false, "onField": false,
        })
    }));
    Json::Array(out)
}

pub(crate) fn resolve(
    schema: &Schema,
    parent: &str,
    field: &str,
    args: &Map<String, Json>,
    source: &Json,
) -> Option<Json> {
    match (parent, field) {
        (_, "__schema") => Some(json!({})),
        (_, "__type") => args
            .get("name")
            .and_then(Json::as_str)
            .filter(|n| schema.get(n).is_some())
            .map(named),
        ("__Schema", "types") => Some(schema.types().map(|t| named(&t.name)).collect()),
        ("__Schema", "queryType") => Some(named(&schema.query)),
        ("__Schema", "mutationType") => schema.mutation.as_deref().map(named),
        ("__Schema", "subscriptionType") => schema.subscription.as_deref().map(named),
        ("__Schema", "directives") => Some(directives(schema)),
        ("__Type", _) => match source["__name"].as_str() {
            Some(n) => type_field(schema, schema.get(n)?, field, args),
            None => match field {
                "kind" => Some(source["__kind"].clone()),
                "ofType" => Some(source["__of"].clone()),
                _ => None,
            },
        },
        _ => source.get(field).cloned(),
    }
}
