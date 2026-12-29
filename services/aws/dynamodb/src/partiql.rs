//! PartiQL: each statement is turned into the item operation that does the same, with
//! expressions over generated names and values.

use crate::{err, invalid, DynamoDb, Table};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_cloud_aws::partiql::{head, tokens, Head, Token, Verb};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Map, Value};

fn syntax() -> CloudError {
    invalid("Statement wasn't well formed, can't be processed")
}

fn unsupported(what: &str) -> CloudError {
    invalid(format!("MCLE does not support {what} in PartiQL"))
}

struct Parser<'a> {
    tokens: &'a [Token],
    at: usize,
    parameters: std::slice::Iter<'a, Value>,
    names: Map<String, Value>,
    values: Map<String, Value>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.at)
    }

    fn next(&mut self) -> Result<&'a Token, CloudError> {
        let t = self.tokens.get(self.at).ok_or_else(syntax)?;
        self.at += 1;
        Ok(t)
    }

    fn eat(&mut self, symbol: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Symbol(s)) if *s == symbol);
        self.at += usize::from(found);
        found
    }

    fn word(&mut self, keyword: &str) -> bool {
        let found = self.peek().is_some_and(|t| t.is(keyword));
        self.at += usize::from(found);
        found
    }

    fn name(&mut self, name: &str) -> String {
        let key = format!("#n{}", self.names.len());
        self.names.insert(key.clone(), json!(name));
        key
    }

    fn placeholder(&mut self, value: Value) -> String {
        let key = format!(":v{}", self.values.len());
        self.values.insert(key.clone(), value);
        key
    }

    /// Whether the next token starts a literal or a `?`.
    fn at_value(&self) -> bool {
        match self.peek() {
            Some(Token::Text(_) | Token::Number(_)) => true,
            Some(Token::Symbol(s)) => matches!(*s, "?" | "{" | "[" | "<<" | "-"),
            Some(t) => t.is("true") || t.is("false") || t.is("null"),
            None => false,
        }
    }

    /// A literal or parameter as an attribute value.
    fn value(&mut self) -> Result<Value, CloudError> {
        Ok(match self.next()? {
            Token::Text(s) => json!({ "S": s }),
            Token::Number(n) => json!({ "N": n }),
            Token::Symbol("-") => match self.next()? {
                Token::Number(n) => json!({"N": format!("-{n}")}),
                _ => return Err(syntax()),
            },
            Token::Symbol("?") => self.parameters.next().cloned().ok_or_else(|| {
                invalid("Number of parameters in request and statement don't match.")
            })?,
            Token::Symbol("{") => {
                let mut map = Map::new();
                while !self.eat("}") {
                    let Token::Text(key) = self.next()? else {
                        return Err(syntax());
                    };
                    if !self.eat(":") {
                        return Err(syntax());
                    }
                    map.insert(key.clone(), self.value()?);
                    self.eat(",");
                }
                json!({ "M": map })
            }
            Token::Symbol("[") => {
                let mut list = Vec::new();
                while !self.eat("]") {
                    list.push(self.value()?);
                    self.eat(",");
                }
                json!({ "L": list })
            }
            Token::Symbol("<<") => {
                let mut members = Vec::new();
                while !self.eat(">>") {
                    members.push(self.value()?);
                    self.eat(",");
                }
                let kind = ["S", "N", "B"]
                    .into_iter()
                    .find(|k| members.first().is_some_and(|m| m.get(*k).is_some()))
                    .ok_or_else(syntax)?;
                let set: Option<Vec<&Value>> = members.iter().map(|m| m.get(kind)).collect();
                let set = set.ok_or_else(|| invalid("A set holds values of one type"))?;
                json!({ format!("{kind}S"): set })
            }
            t if t.is("true") => json!({"BOOL": true}),
            t if t.is("false") => json!({"BOOL": false}),
            t if t.is("null") => json!({"NULL": true}),
            _ => return Err(syntax()),
        })
    }

    /// An attribute path such as `a.b[0]`.
    fn path(&mut self) -> Result<String, CloudError> {
        let first = match self.next()? {
            Token::Word(w) | Token::Name(w) => w,
            _ => return Err(syntax()),
        };
        let mut out = self.name(first);
        loop {
            if self.eat(".") {
                let (Token::Word(w) | Token::Name(w)) = self.next()? else {
                    return Err(syntax());
                };
                let part = self.name(w);
                out = format!("{out}.{part}");
            } else if self.eat("[") {
                let Token::Number(n) = self.next()? else {
                    return Err(syntax());
                };
                out = format!("{out}[{n}]");
                if !self.eat("]") {
                    return Err(syntax());
                }
            } else {
                return Ok(out);
            }
        }
    }

    /// A value, a path or a function call.
    fn operand(&mut self) -> Result<Operand, CloudError> {
        if self.at_value() {
            let v = self.value()?;
            return Ok(Operand {
                text: self.placeholder(v.clone()),
                value: Some(v),
                key: None,
                begins: false,
            });
        }
        let call = matches!(self.tokens.get(self.at + 1), Some(Token::Symbol("(")));
        if let (Some(Token::Word(f)), true) = (self.peek(), call) {
            let f = f.to_ascii_lowercase();
            if !matches!(
                f.as_str(),
                "begins_with"
                    | "contains"
                    | "attribute_type"
                    | "size"
                    | "list_append"
                    | "if_not_exists"
            ) {
                return Err(unsupported(&format!("the function {f}")));
            }
            self.at += 2;
            let mut args: Vec<Operand> = Vec::new();
            while !self.eat(")") {
                args.push(self.operand()?);
                self.eat(",");
            }
            let begins = f == "begins_with";
            let key = args.first().filter(|_| begins).and_then(|a| a.key.clone());
            let args: Vec<&str> = args.iter().map(|a| a.text.as_str()).collect();
            return Ok(Operand {
                text: format!("{f}({})", args.join(", ")),
                value: None,
                key,
                begins,
            });
        }
        let start = self.peek();
        let text = self.path()?;
        // Only a whole attribute can be a key.
        let key = match start {
            Some(Token::Word(w) | Token::Name(w)) if !text.contains(['.', '[']) => Some(w.clone()),
            _ => None,
        };
        Ok(Operand {
            text,
            value: None,
            key,
            begins: false,
        })
    }

    /// One condition, without the `AND`s and `OR`s that join them.
    fn condition(&mut self) -> Result<Condition, CloudError> {
        if self.word("NOT") {
            let inner = self.condition()?;
            return Ok(Condition::other(format!("NOT {}", inner.text)));
        }
        if self.eat("(") {
            let (inner, _) = self.conditions()?;
            if !self.eat(")") {
                return Err(syntax());
            }
            return Ok(Condition::other(format!("({})", joined(&inner))));
        }
        let left = self.operand()?;
        if self.word("IS") {
            let not = self.word("NOT");
            if !self.word("MISSING") {
                return Err(unsupported("IS other than IS [NOT] MISSING"));
            }
            let f = if not {
                "attribute_exists"
            } else {
                "attribute_not_exists"
            };
            return Ok(Condition::other(format!("{f}({})", left.text)));
        }
        if self.word("BETWEEN") {
            let low = self.operand()?.text;
            if !self.word("AND") {
                return Err(syntax());
            }
            let high = self.operand()?.text;
            let text = format!("{} BETWEEN {low} AND {high}", left.text);
            return Ok(Condition {
                key: left.key.map(|k| (k, "BETWEEN")),
                ..Condition::other(text)
            });
        }
        if self.word("IN") {
            let close = if self.eat("[") {
                "]"
            } else if self.eat("(") {
                ")"
            } else {
                return Err(syntax());
            };
            let mut all = Vec::new();
            while !self.eat(close) {
                all.push(self.operand()?.text);
                self.eat(",");
            }
            let text = format!("{} IN ({})", left.text, all.join(", "));
            return Ok(Condition::other(text));
        }
        for op in ["=", "<>", "!=", "<=", ">=", "<", ">"] {
            if self.eat(op) {
                let right = self.operand()?;
                let op = if op == "!=" { "<>" } else { op };
                return Ok(Condition {
                    key: left.key.filter(|_| op != "<>").map(|k| (k, op)),
                    value: right.value,
                    ..Condition::other(format!("{} {op} {}", left.text, right.text))
                });
            }
        }
        // A function is a condition by itself.
        if !left.text.contains('(') {
            return Err(syntax());
        }
        Ok(Condition {
            key: left.key.filter(|_| left.begins).map(|k| (k, "begins_with")),
            ..Condition::other(left.text)
        })
    }

    /// Conditions joined by `AND` and `OR`, and whether only `AND` joins them.
    fn conditions(&mut self) -> Result<(Vec<Condition>, bool), CloudError> {
        let mut all = vec![self.condition()?];
        let mut only_and = true;
        loop {
            let join = if self.word("AND") {
                "AND"
            } else if self.word("OR") {
                only_and = false;
                "OR"
            } else {
                return Ok((all, only_and));
            };
            let mut next = self.condition()?;
            next.join = join;
            all.push(next);
        }
    }

    fn filter(&mut self) -> Result<(Vec<Condition>, bool), CloudError> {
        if self.word("WHERE") {
            self.conditions()
        } else {
            Ok((Vec::new(), true))
        }
    }

    /// `RETURNING ALL|MODIFIED OLD|NEW *`.
    fn returning(&mut self) -> Result<Option<String>, CloudError> {
        if !self.word("RETURNING") {
            return Ok(None);
        }
        let which = if self.word("ALL") {
            "ALL"
        } else if self.word("MODIFIED") {
            "UPDATED"
        } else {
            return Err(syntax());
        };
        let when = if self.word("OLD") {
            "OLD"
        } else if self.word("NEW") {
            "NEW"
        } else {
            return Err(syntax());
        };
        if !self.eat("*") {
            return Err(syntax());
        }
        Ok(Some(format!("{which}_{when}")))
    }

    /// The request body with the names and values its expressions use.
    fn finish(&self, mut body: Value) -> Result<Value, CloudError> {
        if self.peek().is_some() {
            return Err(syntax());
        }
        let used: std::collections::HashSet<String> = body
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(k, _)| k.ends_with("Expression"))
            .filter_map(|(_, v)| v.as_str())
            .flat_map(|e| {
                e.split(|c: char| !(c.is_ascii_alphanumeric() || c == '#' || c == ':'))
                    .map(str::to_string)
            })
            .collect();
        for (field, all) in [
            ("ExpressionAttributeNames", &self.names),
            ("ExpressionAttributeValues", &self.values),
        ] {
            let kept: Map<String, Value> = all
                .iter()
                .filter(|(k, _)| used.contains(*k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if !kept.is_empty() {
                body[field] = Value::Object(kept);
            }
        }
        Ok(body)
    }
}

struct Operand {
    text: String,
    value: Option<Value>,
    /// The attribute, when this can stand for a key in a key condition.
    key: Option<String>,
    begins: bool,
}

struct Condition {
    text: String,
    /// What joins it to the one before.
    join: &'static str,
    /// The attribute and operator, when it could be a key condition.
    key: Option<(String, &'static str)>,
    value: Option<Value>,
}

impl Condition {
    fn other(text: String) -> Condition {
        Condition {
            text,
            join: "AND",
            key: None,
            value: None,
        }
    }
}

fn joined(all: &[Condition]) -> String {
    let mut out = String::new();
    for (i, c) in all.iter().enumerate() {
        if i > 0 {
            out.push_str(&format!(" {} ", c.join));
        }
        out.push_str(&c.text);
    }
    out
}

/// A statement as an item operation and its request.
struct Planned {
    verb: Verb,
    table: String,
    /// `GetItem`, `Query`, `Scan`, `PutItem`, `UpdateItem` or `DeleteItem`.
    op: &'static str,
    body: Value,
}

/// The one `=` on `key` among `AND`ed conditions.
fn equal(all: &[Condition], key: &str) -> Option<(usize, Value)> {
    let mut found = all
        .iter()
        .enumerate()
        .filter(|(_, c)| c.key.as_ref().is_some_and(|k| k.0 == key));
    let (i, c) = found.next()?;
    let value = c.value.clone()?;
    (found.next().is_none() && c.key.as_ref().is_some_and(|k| k.1 == "=")).then_some((i, value))
}

/// Takes the key of one item out of the `WHERE` conditions.
fn item_key(
    t: &Table,
    conditions: &mut Vec<Condition>,
    only_and: bool,
) -> Result<Value, CloudError> {
    let missing =
        || invalid("Where clause does not contain a mandatory equality on all key attributes");
    if !only_and {
        return Err(missing());
    }
    let mut key = Map::new();
    for name in t.key_names() {
        let (i, value) = equal(conditions, name).ok_or_else(missing)?;
        conditions.remove(i);
        key.insert(name.to_string(), value);
    }
    Ok(Value::Object(key))
}

impl DynamoDb {
    /// `single`: the statement must name one item, as in a batch or a transaction.
    fn plan_statement(
        &self,
        ctx: &RequestContext,
        statement: &Value,
        single: bool,
    ) -> Result<Planned, CloudError> {
        let text = statement["Statement"].as_str().unwrap_or_default();
        let all = tokens(text).ok_or_else(syntax)?;
        let Head {
            verb,
            table,
            index,
            after,
        } = head(&all).ok_or_else(syntax)?;
        let parameters = statement["Parameters"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let t = self.table(ctx, &table)?;
        let mut p = Parser {
            tokens: &all,
            at: after,
            parameters: parameters.iter(),
            names: Map::new(),
            values: Map::new(),
        };
        let (op, body) = match verb {
            Verb::Select => {
                let mut columns = Vec::new();
                p.at = 1;
                if !p.eat("*") {
                    loop {
                        columns.push(p.path()?);
                        if !p.eat(",") {
                            break;
                        }
                    }
                }
                if !p.word("FROM") {
                    return Err(syntax());
                }
                p.at = after;
                let (mut conditions, only_and) = p.filter()?;
                let mut order = None;
                if p.word("ORDER") {
                    if !p.word("BY") {
                        return Err(syntax());
                    }
                    let column = match p.next()? {
                        Token::Word(w) | Token::Name(w) => w.clone(),
                        _ => return Err(syntax()),
                    };
                    let forward = !p.word("DESC");
                    p.word("ASC");
                    order = Some((column, forward));
                }
                let mut body = json!({"TableName": t.name});
                if !columns.is_empty() {
                    body["ProjectionExpression"] = json!(columns.join(", "));
                }
                if single {
                    if index.is_some() || order.is_some() {
                        return Err(invalid("A read here takes one item of a table by its key"));
                    }
                    body["Key"] = item_key(&t, &mut conditions, only_and)?;
                    if !conditions.is_empty() {
                        return Err(invalid("A read here takes the key attributes only"));
                    }
                    ("GetItem", body)
                } else {
                    let (pk, sk) = match &index {
                        Some(name) => {
                            body["IndexName"] = json!(name);
                            let i = t.index(name)?;
                            (i.pk.clone(), i.sk.clone())
                        }
                        None => (t.pk.clone(), t.sk.clone()),
                    };
                    let on = |key: &str| {
                        conditions
                            .iter()
                            .filter(|c| c.key.as_ref().is_some_and(|k| k.0 == key))
                            .count()
                    };
                    // A second condition on a key cannot be a filter of a query.
                    let query = only_and
                        && equal(&conditions, &pk).is_some()
                        && sk.as_deref().is_none_or(|sk| on(sk) <= 1);
                    let mut op = "Scan";
                    if query {
                        let mut keys = Vec::new();
                        for name in std::iter::once(&pk).chain(sk.as_ref()) {
                            let at = conditions
                                .iter()
                                .position(|c| c.key.as_ref().is_some_and(|k| &k.0 == name));
                            if let Some(at) = at {
                                keys.push(conditions.remove(at));
                            }
                        }
                        body["KeyConditionExpression"] = json!(joined(&keys));
                        op = "Query";
                    }
                    if !conditions.is_empty() {
                        body["FilterExpression"] = json!(joined(&conditions));
                    }
                    if let Some((column, forward)) = order {
                        if !query || sk.as_deref() != Some(column.as_str()) {
                            return Err(invalid(
                                "ORDER BY takes the sort key, with an equality on the partition key",
                            ));
                        }
                        body["ScanIndexForward"] = json!(forward);
                    }
                    (op, body)
                }
            }
            Verb::Insert => {
                if !p.word("VALUE") {
                    return Err(syntax());
                }
                let item = p.value()?["M"].take();
                if !item.is_object() {
                    return Err(syntax());
                }
                let key = p.name(&t.pk);
                let body = json!({
                    "TableName": t.name, "Item": item,
                    "ConditionExpression": format!("attribute_not_exists({key})"),
                });
                ("PutItem", body)
            }
            Verb::Update => {
                let (mut sets, mut removes) = (Vec::new(), Vec::new());
                loop {
                    if p.word("SET") {
                        loop {
                            let path = p.path()?;
                            if !p.eat("=") {
                                return Err(syntax());
                            }
                            let mut value = p.operand()?.text;
                            for op in ["+", "-"] {
                                if p.eat(op) {
                                    value = format!("{value} {op} {}", p.operand()?.text);
                                }
                            }
                            sets.push(format!("{path} = {value}"));
                            if !p.eat(",") {
                                break;
                            }
                        }
                    } else if p.word("REMOVE") {
                        loop {
                            removes.push(p.path()?);
                            if !p.eat(",") {
                                break;
                            }
                        }
                    } else {
                        break;
                    }
                }
                let mut update = Vec::new();
                for (clause, parts) in [("SET", sets), ("REMOVE", removes)] {
                    if !parts.is_empty() {
                        update.push(format!("{clause} {}", parts.join(", ")));
                    }
                }
                if update.is_empty() {
                    return Err(syntax());
                }
                let (mut conditions, only_and) = p.filter()?;
                let key = item_key(&t, &mut conditions, only_and)?;
                let pk = p.name(&t.pk);
                let mut condition = format!("attribute_exists({pk})");
                if !conditions.is_empty() {
                    condition = format!("{condition} AND ({})", joined(&conditions));
                }
                let mut body = json!({
                    "TableName": t.name, "Key": key,
                    "UpdateExpression": update.join(" "), "ConditionExpression": condition,
                });
                if let Some(r) = p.returning()? {
                    body["ReturnValues"] = json!(r);
                }
                ("UpdateItem", body)
            }
            Verb::Delete => {
                let (mut conditions, only_and) = p.filter()?;
                let key = item_key(&t, &mut conditions, only_and)?;
                let mut body = json!({"TableName": t.name, "Key": key});
                if !conditions.is_empty() {
                    body["ConditionExpression"] = json!(joined(&conditions));
                }
                if let Some(r) = p.returning()? {
                    body["ReturnValues"] = json!(r);
                }
                ("DeleteItem", body)
            }
        };
        if index.is_some() && verb != Verb::Select {
            return Err(syntax());
        }
        if p.parameters.len() != 0 {
            return Err(invalid(
                "Number of parameters in request and statement don't match.",
            ));
        }
        Ok(Planned {
            verb,
            table: t.name.clone(),
            op,
            body: p.finish(body)?,
        })
    }

    fn run(&self, ctx: &RequestContext, plan: &Planned) -> Result<Value, CloudError> {
        self.items_op(ctx, plan.op, &plan.body).map_err(|e| {
            if plan.verb == Verb::Insert && e.code == "ConditionalCheckFailedException" {
                err(
                    ErrorKind::Conflict,
                    "DuplicateItemException",
                    "Duplicate primary key exists in table",
                )
            } else {
                e
            }
        })
    }

    pub(crate) fn partiql(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        match op {
            "ExecuteStatement" => {
                let mut plan = self.plan_statement(ctx, body, false)?;
                if plan.verb == Verb::Select {
                    for k in ["Limit", "ConsistentRead", "ReturnConsumedCapacity"] {
                        if let Some(v) = body.get(k) {
                            plan.body[k] = v.clone();
                        }
                    }
                    if let Some(token) = body["NextToken"].as_str() {
                        plan.body["ExclusiveStartKey"] = B64
                            .decode(token)
                            .ok()
                            .and_then(|b| serde_json::from_slice(&b).ok())
                            .ok_or_else(|| invalid("Invalid NextToken"))?;
                    }
                } else if let Some(v) = body.get("ReturnConsumedCapacity") {
                    plan.body["ReturnConsumedCapacity"] = v.clone();
                }
                let mut got = self.run(ctx, &plan)?;
                let mut out = json!({ "Items": [] });
                if plan.verb == Verb::Select {
                    out["Items"] = got["Items"].take();
                    if let Some(last) = got.get("LastEvaluatedKey") {
                        out["NextToken"] =
                            json!(B64.encode(serde_json::to_vec(last).unwrap_or_default()));
                        out["LastEvaluatedKey"] = last.clone();
                    }
                } else if let Some(a) = got.get("Attributes") {
                    out["Items"] = json!([a]);
                }
                if let Some(c) = got.get("ConsumedCapacity") {
                    out["ConsumedCapacity"] = c.clone();
                }
                Ok(out)
            }
            "BatchExecuteStatement" => {
                let statements = list(body, "Statements", 25)?;
                let mut plans = Vec::new();
                for s in statements {
                    plans.push(self.plan_statement(ctx, s, true));
                }
                same_kind(plans.iter().filter_map(|p| p.as_ref().ok()))?;
                let responses: Vec<Value> = plans
                    .into_iter()
                    .map(|plan| {
                        let (table, result) = match plan {
                            Ok(p) => (Some(p.table.clone()), self.run(ctx, &p)),
                            Err(e) => (None, Err(e)),
                        };
                        let mut r = json!({});
                        if let Some(t) = table {
                            r["TableName"] = json!(t);
                        }
                        match result {
                            Ok(got) => {
                                if let Some(item) = got.get("Item") {
                                    r["Item"] = item.clone();
                                }
                            }
                            Err(e) => {
                                // Batch error codes drop the `Exception` suffix.
                                let code = e.code.trim_end_matches("Exception");
                                let code = match code {
                                    "Validation" => "ValidationError",
                                    c => c,
                                };
                                r["Error"] = json!({"Code": code, "Message": e.message});
                            }
                        }
                        r
                    })
                    .collect();
                Ok(json!({ "Responses": responses }))
            }
            _ => {
                let statements = list(body, "TransactStatements", 100)?;
                let plans: Vec<Planned> = statements
                    .iter()
                    .map(|s| self.plan_statement(ctx, s, true))
                    .collect::<Result<_, _>>()?;
                same_kind(plans.iter())?;
                let reads = plans[0].verb == Verb::Select;
                let items: Vec<Value> = plans
                    .into_iter()
                    .map(|p| {
                        let kind = match p.op {
                            "GetItem" => "Get",
                            "PutItem" => "Put",
                            "UpdateItem" => "Update",
                            _ => "Delete",
                        };
                        json!({ kind: p.body })
                    })
                    .collect();
                let mut request = json!({ "TransactItems": items });
                for k in ["ReturnConsumedCapacity", "ClientRequestToken"] {
                    if let Some(v) = body.get(k) {
                        request[k] = v.clone();
                    }
                }
                let op = if reads {
                    "TransactGetItems"
                } else {
                    "TransactWriteItems"
                };
                self.items_op(ctx, op, &request)
            }
        }
    }
}

fn list<'a>(body: &'a Value, field: &str, most: usize) -> Result<&'a [Value], CloudError> {
    body[field]
        .as_array()
        .map(Vec::as_slice)
        .filter(|a| !a.is_empty() && a.len() <= most)
        .ok_or_else(|| invalid(format!("{field} must hold between 1 and {most} statements")))
}

/// Reads and writes do not mix in a batch or a transaction.
fn same_kind<'a>(plans: impl Iterator<Item = &'a Planned>) -> Result<(), CloudError> {
    let mut kinds = plans.map(|p| p.verb == Verb::Select);
    match kinds.next() {
        Some(first) if kinds.any(|k| k != first) => Err(invalid(
            "Read and write statements cannot be in the same request",
        )),
        _ => Ok(()),
    }
}
