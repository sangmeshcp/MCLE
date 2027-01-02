use crate::ast::{Directive, OperationKind, Type, Value};
use crate::parse::{ParseError, Parser, SchemaDefinition};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Scalar,
    Object,
    Interface,
    Union,
    Enum,
    InputObject,
}

impl Kind {
    /// The `__TypeKind` value.
    pub fn introspection(self) -> &'static str {
        match self {
            Kind::Scalar => "SCALAR",
            Kind::Object => "OBJECT",
            Kind::Interface => "INTERFACE",
            Kind::Union => "UNION",
            Kind::Enum => "ENUM",
            Kind::InputObject => "INPUT_OBJECT",
        }
    }
}

#[derive(Clone, Debug)]
pub struct InputValue {
    pub name: String,
    pub description: Option<String>,
    pub ty: Type,
    pub default: Option<Value>,
    pub directives: Vec<Directive>,
}

#[derive(Clone, Debug)]
pub struct Field {
    pub name: String,
    pub description: Option<String>,
    pub args: Vec<InputValue>,
    pub ty: Type,
    pub directives: Vec<Directive>,
}

#[derive(Clone, Debug)]
pub struct TypeDef {
    pub name: String,
    pub kind: Kind,
    pub description: Option<String>,
    pub fields: Vec<Field>,
    pub interfaces: Vec<String>,
    pub members: Vec<String>,
    /// Enum values.
    pub values: Vec<InputValue>,
    /// Input object fields.
    pub inputs: Vec<InputValue>,
    pub directives: Vec<Directive>,
    /// Byte range of the definition in the schema source; zero for built-in types.
    pub span: (usize, usize),
}

impl TypeDef {
    pub(crate) fn new(name: &str, kind: Kind) -> TypeDef {
        TypeDef {
            name: name.into(),
            kind,
            description: None,
            fields: Vec::new(),
            interfaces: Vec::new(),
            members: Vec::new(),
            values: Vec::new(),
            inputs: Vec::new(),
            directives: Vec::new(),
            span: (0, 0),
        }
    }

    pub fn field(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.name == name)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DirectiveDef {
    pub name: String,
    pub description: Option<String>,
    pub args: Vec<InputValue>,
    pub locations: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Schema {
    types: BTreeMap<String, TypeDef>,
    pub(crate) directives: Vec<DirectiveDef>,
    pub query: String,
    pub mutation: Option<String>,
    pub subscription: Option<String>,
}

const BUILTIN: [&str; 5] = ["Int", "Float", "String", "Boolean", "ID"];

impl Schema {
    /// Parses and checks a schema document. `scalars` are further scalar types the server
    /// defines, which the document may use without declaring.
    pub fn parse(source: &str, scalars: &[&str]) -> Result<Schema, ParseError> {
        let mut p = Parser::new(source)?;
        let mut types = BTreeMap::new();
        let mut extensions = Vec::new();
        let mut directives = Vec::new();
        let mut roots = Vec::new();
        let fail = |message: String| ParseError {
            message,
            pos: Default::default(),
        };
        for name in BUILTIN.iter().chain(scalars) {
            types.insert(name.to_string(), TypeDef::new(name, Kind::Scalar));
        }
        while !p.done() {
            match p.definition()? {
                SchemaDefinition::Schema { roots: r, .. } => roots.extend(r),
                SchemaDefinition::Directive {
                    name,
                    description,
                    args,
                    locations,
                } => directives.push(DirectiveDef {
                    name,
                    description,
                    args,
                    locations,
                }),
                SchemaDefinition::Type { def, extend: true } => extensions.push(*def),
                SchemaDefinition::Type { def, extend: false } => {
                    if def.name.starts_with("__") {
                        return Err(fail(format!("The name {} is reserved", def.name)));
                    }
                    let name = def.name.clone();
                    if types.insert(name.clone(), *def).is_some() {
                        return Err(fail(format!("Type {name} is defined more than once")));
                    }
                }
            }
        }
        for e in extensions {
            let t = types
                .get_mut(&e.name)
                .filter(|t| t.kind == e.kind)
                .ok_or_else(|| fail(format!("Cannot extend unknown type {}", e.name)))?;
            t.fields.extend(e.fields);
            t.interfaces.extend(e.interfaces);
            t.members.extend(e.members);
            t.values.extend(e.values);
            t.inputs.extend(e.inputs);
            t.directives.extend(e.directives);
        }
        let root = |op: &str, default: &str| -> Option<String> {
            match roots.iter().find(|(o, _)| o == op) {
                Some((_, t)) => Some(t.clone()),
                None if roots.is_empty() && types.contains_key(default) => Some(default.into()),
                None => None,
            }
        };
        let query = root("query", "Query")
            .ok_or_else(|| fail("There is no top level schema object defined".into()))?;
        let mutation = root("mutation", "Mutation");
        let subscription = root("subscription", "Subscription");
        let mut schema = Schema {
            query,
            mutation,
            subscription,
            directives,
            types,
        };
        schema.check().map_err(fail)?;
        crate::introspect::add_types(&mut schema)?;
        Ok(schema)
    }

    fn check(&self) -> Result<(), String> {
        for root in [
            Some(&self.query),
            self.mutation.as_ref(),
            self.subscription.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if self.get(root).map(|t| t.kind) != Some(Kind::Object) {
                return Err(format!("The root type {root} is not an object type"));
            }
        }
        let output = |t: &Type, of: &str| match self.get(t.name()).map(|t| t.kind) {
            None => Err(format!("{of} uses the unknown type {}", t.name())),
            Some(Kind::InputObject) => Err(format!("{of} cannot return the input {}", t.name())),
            Some(_) => Ok(()),
        };
        let input = |v: &InputValue, of: &str| match self.get(v.ty.name()).map(|t| t.kind) {
            None => Err(format!("{of} uses the unknown type {}", v.ty.name())),
            Some(Kind::Scalar | Kind::Enum | Kind::InputObject) => Ok(()),
            Some(_) => Err(format!("{of} cannot take the output type {}", v.ty.name())),
        };
        for t in self.types.values() {
            let mut seen = std::collections::BTreeSet::new();
            let names = t
                .fields
                .iter()
                .map(|f| &f.name)
                .chain(t.values.iter().map(|v| &v.name))
                .chain(t.inputs.iter().map(|v| &v.name));
            for n in names {
                if !seen.insert(n) {
                    return Err(format!("{}.{n} is defined more than once", t.name));
                }
            }
            let empty = match t.kind {
                Kind::Object | Kind::Interface => t.fields.is_empty(),
                Kind::Union => t.members.is_empty(),
                Kind::Enum => t.values.is_empty(),
                Kind::InputObject => t.inputs.is_empty(),
                Kind::Scalar => false,
            };
            if empty {
                return Err(format!("Type {} has no members", t.name));
            }
            for f in &t.fields {
                let of = format!("{}.{}", t.name, f.name);
                output(&f.ty, &of)?;
                for a in &f.args {
                    input(a, &of)?;
                }
            }
            for v in &t.inputs {
                input(v, &format!("{}.{}", t.name, v.name))?;
            }
            for m in &t.members {
                if self.get(m).map(|t| t.kind) != Some(Kind::Object) {
                    return Err(format!("Union {} has the non-object member {m}", t.name));
                }
            }
            for i in &t.interfaces {
                let def = self
                    .get(i)
                    .filter(|d| d.kind == Kind::Interface)
                    .ok_or_else(|| format!("{} implements {i}, not an interface", t.name))?;
                for f in &def.fields {
                    if t.field(&f.name).is_none() {
                        return Err(format!("{} lacks the field {} of {i}", t.name, f.name));
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn insert(&mut self, def: TypeDef) {
        self.types.insert(def.name.clone(), def);
    }

    pub fn get(&self, name: &str) -> Option<&TypeDef> {
        self.types.get(name)
    }

    pub fn types(&self) -> impl Iterator<Item = &TypeDef> {
        self.types.values()
    }

    pub fn root(&self, kind: OperationKind) -> Option<&str> {
        match kind {
            OperationKind::Query => Some(&self.query),
            OperationKind::Mutation => self.mutation.as_deref(),
            OperationKind::Subscription => self.subscription.as_deref(),
        }
    }

    /// Whether a value of the object type `object` can be used where `abstract_or_object` is
    /// expected.
    pub fn applies(&self, object: &str, abstract_or_object: &str) -> bool {
        object == abstract_or_object
            || self.get(abstract_or_object).is_some_and(|t| {
                t.members.iter().any(|m| m == object)
                    || self
                        .get(object)
                        .is_some_and(|o| o.interfaces.iter().any(|i| i == abstract_or_object))
            })
    }

    pub(crate) fn object_types_of<'a>(
        &'a self,
        abstract_or_object: &'a str,
    ) -> impl Iterator<Item = &'a TypeDef> {
        self.types
            .values()
            .filter(move |t| t.kind == Kind::Object && self.applies(&t.name, abstract_or_object))
    }
}
