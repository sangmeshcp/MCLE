use crate::ast::*;
use crate::lex::{lex, Tok, Token};
use crate::schema::{Field, InputValue, Kind, TypeDef};

/// How deeply selections, values and types may nest.
const MAX_DEPTH: usize = 64;
const MAX_TOKENS: usize = 100_000;

#[derive(Clone, Debug)]
pub struct ParseError {
    pub message: String,
    pub pos: Pos,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} at line {}, column {}",
            self.message, self.pos.line, self.pos.column
        )
    }
}

impl std::error::Error for ParseError {}

pub(crate) struct Parser {
    tokens: Vec<Token>,
    at: usize,
    depth: usize,
}

type Result<T> = std::result::Result<T, ParseError>;

impl Parser {
    pub(crate) fn new(source: &str) -> Result<Parser> {
        let tokens = lex(source)?;
        if tokens.len() > MAX_TOKENS {
            return Err(ParseError {
                message: format!("The document has more than {MAX_TOKENS} tokens"),
                pos: Pos { line: 1, column: 1 },
            });
        }
        Ok(Parser {
            tokens,
            at: 0,
            depth: 0,
        })
    }

    fn peek(&self) -> &Tok {
        &self.tokens[self.at].tok
    }

    fn pos(&self) -> Pos {
        self.tokens[self.at].pos
    }

    fn fail<T>(&self, wanted: &str) -> Result<T> {
        let found = match self.peek() {
            Tok::Name(s) | Tok::Int(s) | Tok::Float(s) => format!("'{s}'"),
            Tok::String(_) => "a string".into(),
            Tok::Punct(p) => format!("'{p}'"),
            Tok::End => "the end of the document".into(),
        };
        Err(ParseError {
            message: format!("Expected {wanted}, found {found}"),
            pos: self.pos(),
        })
    }

    fn next(&mut self) -> Tok {
        let t = self.tokens[self.at].tok.clone();
        if self.at + 1 < self.tokens.len() {
            self.at += 1;
        }
        t
    }

    pub(crate) fn done(&self) -> bool {
        matches!(self.peek(), Tok::End)
    }

    fn eat(&mut self, p: &str) -> bool {
        let hit = matches!(self.peek(), Tok::Punct(x) if *x == p);
        if hit {
            self.next();
        }
        hit
    }

    fn expect(&mut self, p: &str) -> Result<()> {
        if self.eat(p) {
            return Ok(());
        }
        self.fail(&format!("'{p}'"))
    }

    fn keyword(&mut self, word: &str) -> bool {
        let hit = matches!(self.peek(), Tok::Name(n) if n == word);
        if hit {
            self.next();
        }
        hit
    }

    fn name(&mut self) -> Result<String> {
        match self.peek() {
            Tok::Name(_) => match self.next() {
                Tok::Name(n) => Ok(n),
                _ => self.fail("a name"),
            },
            _ => self.fail("a name"),
        }
    }

    fn enter(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(ParseError {
                message: format!("The document nests more than {MAX_DEPTH} levels"),
                pos: self.pos(),
            });
        }
        Ok(())
    }

    fn value(&mut self, constant: bool) -> Result<Value> {
        self.enter()?;
        let v = match self.peek().clone() {
            Tok::Punct("$") if !constant => {
                self.next();
                Value::Variable(self.name()?)
            }
            Tok::Int(s) => {
                self.next();
                Value::Int(s)
            }
            Tok::Float(s) => {
                self.next();
                Value::Float(s)
            }
            Tok::String(s) => {
                self.next();
                Value::String(s)
            }
            Tok::Name(n) => {
                self.next();
                match n.as_str() {
                    "true" => Value::Bool(true),
                    "false" => Value::Bool(false),
                    "null" => Value::Null,
                    _ => Value::Enum(n),
                }
            }
            Tok::Punct("[") => {
                self.next();
                let mut items = Vec::new();
                while !self.eat("]") {
                    items.push(self.value(constant)?);
                }
                Value::List(items)
            }
            Tok::Punct("{") => {
                self.next();
                let mut fields: Vec<(String, Value)> = Vec::new();
                while !self.eat("}") {
                    let name = self.name()?;
                    self.expect(":")?;
                    if fields.iter().any(|(n, _)| *n == name) {
                        return self.fail("a field name not already used");
                    }
                    fields.push((name, self.value(constant)?));
                }
                Value::Object(fields)
            }
            _ => return self.fail("a value"),
        };
        self.depth -= 1;
        Ok(v)
    }

    fn arguments(&mut self, constant: bool) -> Result<Vec<(String, Value)>> {
        let mut out: Vec<(String, Value)> = Vec::new();
        if !self.eat("(") {
            return Ok(out);
        }
        loop {
            let name = self.name()?;
            self.expect(":")?;
            if out.iter().any(|(n, _)| *n == name) {
                return self.fail("an argument name not already used");
            }
            out.push((name, self.value(constant)?));
            if self.eat(")") {
                return Ok(out);
            }
        }
    }

    fn directives(&mut self, constant: bool) -> Result<Vec<Directive>> {
        let mut out = Vec::new();
        while self.eat("@") {
            out.push(Directive {
                name: self.name()?,
                args: self.arguments(constant)?,
            });
        }
        Ok(out)
    }

    fn type_ref(&mut self) -> Result<Type> {
        self.enter()?;
        let mut t = if self.eat("[") {
            let inner = self.type_ref()?;
            self.expect("]")?;
            Type::List(Box::new(inner))
        } else {
            Type::Named(self.name()?)
        };
        if self.eat("!") {
            t = Type::NonNull(Box::new(t));
        }
        self.depth -= 1;
        Ok(t)
    }

    fn selection_set(&mut self) -> Result<Vec<Selection>> {
        self.enter()?;
        self.expect("{")?;
        let mut out = Vec::new();
        loop {
            out.push(self.selection()?);
            if self.eat("}") {
                break;
            }
        }
        self.depth -= 1;
        Ok(out)
    }

    fn selection(&mut self) -> Result<Selection> {
        let pos = self.pos();
        if self.eat("...") {
            if let Tok::Name(n) = self.peek().clone() {
                if n != "on" {
                    self.next();
                    return Ok(Selection::Spread {
                        name: n,
                        directives: self.directives(false)?,
                    });
                }
            }
            let on = match self.keyword("on") {
                true => Some(self.name()?),
                false => None,
            };
            let directives = self.directives(false)?;
            return Ok(Selection::Inline {
                on,
                directives,
                selections: self.selection_set()?,
            });
        }
        let mut name = self.name()?;
        let mut alias = None;
        if self.eat(":") {
            alias = Some(std::mem::replace(&mut name, self.name()?));
        }
        let args = self.arguments(false)?;
        let directives = self.directives(false)?;
        let selections = match self.peek() {
            Tok::Punct("{") => self.selection_set()?,
            _ => Vec::new(),
        };
        Ok(Selection::Field(FieldSelection {
            alias,
            name,
            args,
            directives,
            selections,
            pos,
        }))
    }

    fn operation(&mut self, kind: OperationKind) -> Result<Operation> {
        let name = match self.peek() {
            Tok::Name(_) => Some(self.name()?),
            _ => None,
        };
        let mut variables: Vec<VariableDef> = Vec::new();
        if self.eat("(") {
            loop {
                self.expect("$")?;
                let name = self.name()?;
                self.expect(":")?;
                let ty = self.type_ref()?;
                let default = match self.eat("=") {
                    true => Some(self.value(true)?),
                    false => None,
                };
                self.directives(true)?;
                if variables.iter().any(|v| v.name == name) {
                    return self.fail("a variable name not already used");
                }
                variables.push(VariableDef { name, ty, default });
                if self.eat(")") {
                    break;
                }
            }
        }
        self.directives(false)?;
        Ok(Operation {
            kind,
            name,
            variables,
            selections: self.selection_set()?,
        })
    }

    fn description(&mut self) -> Option<String> {
        match self.peek() {
            Tok::String(_) => match self.next() {
                Tok::String(s) => Some(s),
                _ => None,
            },
            _ => None,
        }
    }

    fn input_value(&mut self) -> Result<InputValue> {
        let description = self.description();
        let name = self.name()?;
        self.expect(":")?;
        let ty = self.type_ref()?;
        let default = match self.eat("=") {
            true => Some(self.value(true)?),
            false => None,
        };
        Ok(InputValue {
            name,
            description,
            ty,
            default,
            directives: self.directives(true)?,
        })
    }

    fn fields(&mut self) -> Result<Vec<Field>> {
        let mut out = Vec::new();
        if !self.eat("{") {
            return Ok(out);
        }
        while !self.eat("}") {
            let description = self.description();
            let name = self.name()?;
            let mut args = Vec::new();
            if self.eat("(") {
                while !self.eat(")") {
                    args.push(self.input_value()?);
                }
            }
            self.expect(":")?;
            let ty = self.type_ref()?;
            out.push(Field {
                name,
                description,
                args,
                ty,
                directives: self.directives(true)?,
            });
        }
        Ok(out)
    }

    /// One definition of a schema document: a type, `schema`, `directive` or an extension.
    pub(crate) fn definition(&mut self) -> Result<SchemaDefinition> {
        let from = self.tokens[self.at].start;
        let description = self.description();
        let extend = self.keyword("extend");
        let keyword = self.name()?;
        if keyword == "schema" {
            self.directives(true)?;
            let mut roots = Vec::new();
            if self.eat("{") {
                while !self.eat("}") {
                    let op = self.name()?;
                    self.expect(":")?;
                    roots.push((op, self.name()?));
                }
            }
            return Ok(SchemaDefinition::Schema { roots });
        }
        if keyword == "directive" {
            self.expect("@")?;
            let name = self.name()?;
            let mut args = Vec::new();
            if self.eat("(") {
                while !self.eat(")") {
                    args.push(self.input_value()?);
                }
            }
            self.keyword("repeatable");
            if !self.keyword("on") {
                return self.fail("'on'");
            }
            self.eat("|");
            let mut locations = vec![self.name()?];
            while self.eat("|") {
                locations.push(self.name()?);
            }
            return Ok(SchemaDefinition::Directive {
                name,
                description,
                args,
                locations,
            });
        }
        let kind = match keyword.as_str() {
            "scalar" => Kind::Scalar,
            "type" => Kind::Object,
            "interface" => Kind::Interface,
            "union" => Kind::Union,
            "enum" => Kind::Enum,
            "input" => Kind::InputObject,
            _ => {
                self.at -= 1;
                return self.fail("a type system definition");
            }
        };
        let name = self.name()?;
        let mut def = TypeDef::new(&name, kind);
        def.description = description;
        if matches!(kind, Kind::Object | Kind::Interface) && self.keyword("implements") {
            self.eat("&");
            def.interfaces.push(self.name()?);
            while self.eat("&") || matches!(self.peek(), Tok::Name(_)) {
                def.interfaces.push(self.name()?);
            }
        }
        def.directives = self.directives(true)?;
        match kind {
            Kind::Object | Kind::Interface => def.fields = self.fields()?,
            Kind::Union => {
                if self.eat("=") {
                    self.eat("|");
                    def.members.push(self.name()?);
                    while self.eat("|") {
                        def.members.push(self.name()?);
                    }
                }
            }
            Kind::Enum => {
                if self.eat("{") {
                    while !self.eat("}") {
                        let description = self.description();
                        let name = self.name()?;
                        def.values.push(InputValue {
                            name,
                            description,
                            ty: Type::Named(def.name.clone()),
                            default: None,
                            directives: self.directives(true)?,
                        });
                    }
                }
            }
            Kind::InputObject => {
                if self.eat("{") {
                    while !self.eat("}") {
                        def.inputs.push(self.input_value()?);
                    }
                }
            }
            Kind::Scalar => {}
        }
        let to = self.tokens[self.at.saturating_sub(1)].end;
        def.span = (from, to);
        Ok(SchemaDefinition::Type {
            def: Box::new(def),
            extend,
        })
    }
}

pub(crate) enum SchemaDefinition {
    Schema {
        roots: Vec<(String, String)>,
    },
    Directive {
        name: String,
        description: Option<String>,
        args: Vec<InputValue>,
        locations: Vec<String>,
    },
    Type {
        def: Box<TypeDef>,
        extend: bool,
    },
}

/// Parses an executable document (a request's `query`).
pub fn parse_document(source: &str) -> Result<Document> {
    let mut p = Parser::new(source)?;
    let mut doc = Document::default();
    while !p.done() {
        if matches!(p.peek(), Tok::Punct("{")) {
            let selections = p.selection_set()?;
            doc.operations.push(Operation {
                kind: OperationKind::Query,
                name: None,
                variables: Vec::new(),
                selections,
            });
            continue;
        }
        let word = p.name()?;
        match word.as_str() {
            "query" => doc.operations.push(p.operation(OperationKind::Query)?),
            "mutation" => doc.operations.push(p.operation(OperationKind::Mutation)?),
            "subscription" => doc
                .operations
                .push(p.operation(OperationKind::Subscription)?),
            "fragment" => {
                let name = p.name()?;
                if !p.keyword("on") {
                    return p.fail("'on'");
                }
                let on = p.name()?;
                p.directives(false)?;
                let selections = p.selection_set()?;
                if doc
                    .fragments
                    .insert(name, Fragment { on, selections })
                    .is_some()
                {
                    return p.fail("a fragment name not already used");
                }
            }
            _ => {
                p.at -= 1;
                return p.fail("an operation or a fragment");
            }
        }
    }
    if doc.operations.is_empty() {
        return p.fail("an operation");
    }
    Ok(doc)
}

/// Parses text holding exactly one named type definition.
pub fn parse_type_definition(source: &str) -> Result<TypeDef> {
    let mut p = Parser::new(source)?;
    let def = p.definition()?;
    match def {
        SchemaDefinition::Type { def, extend: false } if p.done() => Ok(*def),
        _ => p.fail("exactly one type definition"),
    }
}

/// The named type definitions of a schema document, which need not be complete or consistent.
pub fn parse_types(source: &str) -> Result<Vec<TypeDef>> {
    let mut p = Parser::new(source)?;
    let mut out = Vec::new();
    while !p.done() {
        if let SchemaDefinition::Type { def, .. } = p.definition()? {
            out.push(*def);
        }
    }
    Ok(out)
}
